mod storage;
mod sys;
mod transfer;

use tauri::{
    menu::{Menu, MenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    Emitter, Manager,
};

fn show_main(app: &tauri::AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
        let _ = w.unminimize();
        let _ = w.set_focus();
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        // второй запуск (например, из меню проводника) передаёт аргументы первому
        .plugin(tauri_plugin_single_instance::init(|app, argv, _cwd| {
            show_main(app);
            let args: Vec<String> = argv.into_iter().skip(1).collect();
            if !args.is_empty() {
                let _ = app.emit("open-paths", args);
            }
        }))
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        .setup(|app| {
            let dir = app.path().app_data_dir()?;
            std::fs::create_dir_all(&dir)?;
            app.manage(transfer::AppState::new(dir));

            let show = MenuItem::with_id(app, "show", "Открыть Kometa", true, None::<&str>)?;
            let quit = MenuItem::with_id(app, "quit", "Выйти", true, None::<&str>)?;
            let menu = Menu::with_items(app, &[&show, &quit])?;
            let mut tray = TrayIconBuilder::new()
                .tooltip("Kometa")
                .menu(&menu)
                .show_menu_on_left_click(false)
                .on_menu_event(|app, ev| match ev.id.as_ref() {
                    "show" => show_main(app),
                    "quit" => app.exit(0),
                    _ => {}
                })
                .on_tray_icon_event(|tray, ev| {
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } = ev
                    {
                        show_main(tray.app_handle());
                    }
                });
            if let Some(icon) = app.default_window_icon() {
                tray = tray.icon(icon.clone());
            }
            tray.build(app)?;
            Ok(())
        })
        // крестик сворачивает в трей, передачи продолжаются
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                let _ = window.hide();
            }
        })
        .invoke_handler(tauri::generate_handler![
            transfer::app_info,
            transfer::startup_paths,
            transfer::shell_integration,
            transfer::reveal_path,
            transfer::prepare_send,
            transfer::list_shares,
            transfer::stop_share,
            transfer::fetch_offer,
            transfer::decline_offer,
            transfer::accept_offer,
            transfer::list_transfers,
            transfer::pause_transfer,
            transfer::resume_transfer,
            transfer::cancel_transfer,
            transfer::clear_finished,
            transfer::list_trusted,
            transfer::remove_trusted,
            transfer::get_settings,
            transfer::set_speed_limit,
            transfer::set_hash_threads,
        ])
        .run(tauri::generate_context!())
        .expect("error while running Kometa");
}
