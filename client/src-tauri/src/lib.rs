//! The tray client's shell: the data folder it shares with the plugin, the
//! tray icon, and the window, which hides to the tray instead of closing.

use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Mutex,
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use tauri::{
    image::Image,
    menu::{Menu, MenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    AppHandle, Emitter, Manager, State, WindowEvent, Wry,
};
use tauri_plugin_autostart::MacosLauncher;
use tauri_plugin_opener::OpenerExt;

mod codex;
mod common;
mod gemini;
mod hermes;
mod jsonc;
mod openclaw;
mod opencode;
mod platforms;
mod yamlcfg;

/// The files the client shares with the plugin.
const SHARED_FILES: [&str; 4] = ["library.json", "claude-code-skills.json", "next-session.json", "client.json"];

/// Whether `name` is one of the data folder's files: those shared with the plugin, and each other
/// platform's two (`<id>.json`, `<id>-skills.json`). No other name in the folder is read or written.
fn is_data_file(name: &str) -> bool {
    SHARED_FILES.contains(&name)
        || platforms::IDS.iter().any(|id| name.strip_prefix(id).is_some_and(|rest| rest == ".json" || rest == "-skills.json"))
}

/// What the login item starts the app with: it waits in the tray, its window hidden.
const MINIMIZED: &str = "--minimized";

/// The app icon's frames, each a PNG: the small-size cut up to 48 px, the full drawing above it.
const ICON_ICO: &[u8] = include_bytes!("../icons/icon.ico");

/// The PNG of the frame of an .ico file for an icon drawn `size` pixels square: that size, else
/// the next larger one (scaled down reads better than scaled up), else the largest there is.
fn ico_frame(ico: &[u8], size: u32) -> Option<&[u8]> {
    let count = usize::from(u16::from_le_bytes([*ico.get(4)?, *ico.get(5)?]));
    let mut frames: Vec<(u32, &[u8])> = (0..count)
        .filter_map(|index| {
            let entry = ico.get(6 + index * 16..6 + index * 16 + 16)?;
            let side = if entry[0] == 0 { 256 } else { u32::from(entry[0]) };
            let length = usize::try_from(u32::from_le_bytes(entry[8..12].try_into().ok()?)).ok()?;
            let offset = usize::try_from(u32::from_le_bytes(entry[12..16].try_into().ok()?)).ok()?;
            let data = ico.get(offset..offset.checked_add(length)?)?;
            data.starts_with(b"\x89PNG").then_some((side, data))
        })
        .collect();
    frames.sort_by_key(|(side, _)| *side);
    frames
        .iter()
        .find(|(side, _)| *side >= size)
        .or(frames.last())
        .map(|(_, data)| *data)
}

/// Whether the window stays hidden when the page first asks to show it (a start at login).
struct StartHidden(AtomicBool);

/// Keeps the watcher on the data folder alive for as long as the app runs.
struct DataWatcher(#[allow(dead_code)] Mutex<Option<RecommendedWatcher>>);

/// The tray menu's rows, whose labels follow the app's language.
struct TrayItems {
    open: MenuItem<Wry>,
    quit: MenuItem<Wry>,
}

fn env_value(name: &str) -> Option<String> {
    std::env::var(name).ok().map(|value| value.trim().to_string()).filter(|value| !value.is_empty())
}

/// The folder shared with the plugin, by the plugin's rule: SKILL_LOADOUT_HOME, else `.skill-loadout` in the home folder.
fn shared_dir() -> Option<PathBuf> {
    if let Some(own) = env_value("SKILL_LOADOUT_HOME") {
        return Some(PathBuf::from(own));
    }
    env_value("USERPROFILE")
        .or_else(|| env_value("HOME"))
        .map(|home| PathBuf::from(home).join(".skill-loadout"))
}

fn file_path(name: &str) -> Result<PathBuf, String> {
    if !is_data_file(name) {
        return Err(format!("not a data file: {name}"));
    }
    shared_dir().map(|dir| dir.join(name)).ok_or_else(|| "no home folder".to_string())
}

/// Writes the text beside the file, then swaps it in, so that no reader (the plugin) ever sees it half written.
pub(crate) fn write_atomic(path: &Path, text: &str) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let mut temp = path.as_os_str().to_owned();
    temp.push(format!(".{}.tmp", std::process::id()));
    let temp = PathBuf::from(temp);
    fs::write(&temp, text)?;
    let mut last = None;
    // A reader holding the file open can make the swap fail for a moment.
    for attempt in 1..=5 {
        match fs::rename(&temp, path) {
            Ok(()) => return Ok(()),
            Err(error) => {
                last = Some(error);
                std::thread::sleep(Duration::from_millis(40 * attempt));
            }
        }
    }
    let _ = fs::remove_file(&temp);
    Err(last.unwrap_or_else(|| io::Error::other("the file could not be replaced")))
}

#[tauri::command]
fn data_dir() -> Option<String> {
    shared_dir().map(|dir| dir.to_string_lossy().into_owned())
}

#[tauri::command]
fn read_data(name: String) -> Result<Option<String>, String> {
    match fs::read_to_string(file_path(&name)?) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.to_string()),
    }
}

#[tauri::command]
fn write_data(name: String, text: String) -> Result<(), String> {
    write_atomic(&file_path(&name)?, &text).map_err(|error| error.to_string())
}

#[tauri::command]
fn remove_data(name: String) -> Result<(), String> {
    match fs::remove_file(file_path(&name)?) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error.to_string()),
        _ => Ok(()),
    }
}

#[tauri::command]
fn open_data_dir(app: AppHandle) -> Result<(), String> {
    let dir = shared_dir().ok_or("no home folder")?;
    fs::create_dir_all(&dir).map_err(|error| error.to_string())?;
    app.opener()
        .open_path(dir.to_string_lossy(), None::<&str>)
        .map_err(|error| error.to_string())
}

/// Where a platform (Codex, Hermes, ...) is and where its settings are; null where it isn't installed.
#[tauri::command]
async fn platform_info(platform: String) -> Option<serde_json::Value> {
    tauri::async_runtime::spawn_blocking(move || platforms::info(&platform)).await.ok().flatten()
}

/// Every skill a platform has, as the platform lists them.
#[tauri::command]
async fn platform_skills(platform: String) -> Result<serde_json::Value, String> {
    tauri::async_runtime::spawn_blocking(move || platforms::skills(&platform)).await.map_err(|error| error.to_string())?
}

/// Switches off `names` for a platform's new sessions (the Agent `agent`; null for every skill).
#[tauri::command]
async fn platform_apply(platform: String, agent: Option<String>, names: Vec<String>) -> Result<serde_json::Value, String> {
    let dir = shared_dir().ok_or("no home folder")?;
    tauri::async_runtime::spawn_blocking(move || platforms::apply(&platform, &dir, agent, names))
        .await
        .map_err(|error| error.to_string())?
}

/// Opens the folder a platform's settings are in, in Explorer.
#[tauri::command]
fn open_platform_dir(app: AppHandle, platform: String) -> Result<(), String> {
    let dir = platforms::folder(&platform).ok_or("no home folder")?;
    app.opener()
        .open_path(dir.to_string_lossy(), None::<&str>)
        .map_err(|error| error.to_string())
}

/// The page asks for the window once it has drawn; a start at login keeps it in the tray.
#[tauri::command]
fn show_main(app: AppHandle, hidden: State<'_, StartHidden>) {
    if !hidden.0.swap(false, Ordering::SeqCst) {
        show_window(&app);
    }
}

/// The window's title and the tray menu's rows, in the language the page shows.
#[tauri::command]
fn set_labels(app: AppHandle, items: State<'_, TrayItems>, title: String, open: String, quit: String) -> Result<(), String> {
    if let Some(window) = app.get_webview_window("main") {
        window.set_title(&title).map_err(|error| error.to_string())?;
    }
    if let Some(tray) = app.tray_by_id("main") {
        tray.set_tooltip(Some(&title)).map_err(|error| error.to_string())?;
    }
    items.open.set_text(open).map_err(|error| error.to_string())?;
    items.quit.set_text(quit).map_err(|error| error.to_string())
}

fn show_window(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
    }
}

fn build_tray(app: &tauri::App) -> tauri::Result<()> {
    let open = MenuItem::with_id(app, "open", "Open Lodestar", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&open, &quit])?;
    let mut tray = TrayIconBuilder::with_id("main")
        .tooltip("Lodestar")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id().as_ref() {
            "open" => show_window(app),
            "quit" => app.exit(0),
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                show_window(tray.app_handle());
            }
        });
    // The notification area draws its icons at 16 px times the display's scale (24 px at 150 %).
    // The icon's own frame for that size, its small-size cut, is used: Tauri's default is the
    // largest frame, the full drawing, which loses its detail when shrunk that far.
    let scale = app.primary_monitor().ok().flatten().map_or(1.0, |monitor| monitor.scale_factor());
    let size = (16.0 * scale).round() as u32;
    let icon = ico_frame(ICON_ICO, size)
        .and_then(|png| Image::from_bytes(png).ok())
        .or_else(|| app.default_window_icon().cloned());
    if let Some(icon) = icon {
        tray = tray.icon(icon);
    }
    tray.build(app)?;
    app.manage(TrayItems { open, quit });
    Ok(())
}

/// Tells the page when a shared file changes on disk, whoever changed it.
fn watch_data(app: &AppHandle) -> Option<RecommendedWatcher> {
    let dir = shared_dir()?;
    fs::create_dir_all(&dir).ok()?;
    let handle = app.clone();
    let mut watcher = notify::recommended_watcher(move |result: notify::Result<notify::Event>| {
        let Ok(event) = result else { return };
        if matches!(event.kind, EventKind::Access(_)) {
            return;
        }
        for path in &event.paths {
            if let Some(name) = path.file_name().and_then(|name| name.to_str()) {
                if is_data_file(name) {
                    let _ = handle.emit("data-changed", name);
                }
            }
        }
    })
    .ok()?;
    watcher.watch(&dir, RecursiveMode::NonRecursive).ok()?;
    Some(watcher)
}

/// client.json: the plugin's card mentions the client once it knows the client is here.
fn note_client(app: &AppHandle) {
    let Ok(path) = file_path("client.json") else { return };
    let started = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|since| since.as_millis() as u64)
        .unwrap_or(0);
    let info = serde_json::json!({
        "app": "lodestar",
        "version": app.package_info().version.to_string(),
        "path": std::env::current_exe().map(|exe| exe.to_string_lossy().into_owned()).unwrap_or_default(),
        "startedAt": started,
    });
    if let Ok(text) = serde_json::to_string_pretty(&info) {
        let _ = write_atomic(&path, &format!("{text}\n"));
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let is_minimized = std::env::args().any(|arg| arg == MINIMIZED);
    tauri::Builder::default()
        // A second start shows the running one's window instead.
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| show_window(app)))
        .plugin(tauri_plugin_autostart::init(MacosLauncher::LaunchAgent, Some(vec![MINIMIZED])))
        .plugin(tauri_plugin_opener::init())
        .manage(StartHidden(AtomicBool::new(is_minimized)))
        .invoke_handler(tauri::generate_handler![
            data_dir,
            read_data,
            write_data,
            remove_data,
            open_data_dir,
            show_main,
            set_labels,
            platform_info,
            platform_skills,
            platform_apply,
            open_platform_dir
        ])
        .setup(|app| {
            build_tray(app)?;
            let handle = app.handle().clone();
            app.manage(DataWatcher(Mutex::new(watch_data(&handle))));
            note_client(&handle);
            Ok(())
        })
        .on_window_event(|window, event| {
            // Closing the window leaves the app in the tray; the tray menu quits it.
            if let WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                let _ = window.hide();
            }
        })
        .run(tauri::generate_context!())
        .expect("the app failed to start");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tray_gets_the_frame_drawn_for_its_size() {
        let side = |size| Image::from_bytes(ico_frame(ICON_ICO, size).unwrap()).unwrap().width();
        // At 100 %, 125 %, 150 %, 175 % and 200 %: the small-size cut's own frames, the next larger in between.
        assert_eq!([side(16), side(20), side(24), side(28), side(32)], [16, 20, 24, 30, 32]);
        // Larger than any frame: the largest.
        assert_eq!(side(512), 256);
        assert_eq!(ico_frame(b"not an icon", 16), None);
    }

    #[test]
    fn only_the_data_folders_own_files_are_touched() {
        for name in ["library.json", "client.json", "codex.json", "codex-skills.json", "hermes.json", "openclaw-skills.json"] {
            assert!(is_data_file(name), "{name}");
        }
        for name in ["codex.json.tmp", "other.json", "hermes-skills.jsonx", "../library.json", "codex", "opencode-other.json"] {
            assert!(!is_data_file(name), "{name}");
        }
    }
}
