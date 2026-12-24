#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! The Windows app: a Tauri window over `crosswire-core`. The page in `ui/` talks to the commands in these modules:
//!
//! | module     | what it does                                                            |
//! |------------|-------------------------------------------------------------------------|
//! | `sessions` | starts, stops and steers sessions; passes their events to the page      |
//! | `follow`   | "Follow the window in front": extra connections and who is in front     |
//! | `system`   | this PC and its network: devices, firewall, VB-CABLE, service, discovery |
//! | `window`   | the main window's size and when it shows                                |
//! | `mini`     | the floating mini window                                                |
//! | `tray`     | the tray icon and its menu                                              |
//! | `startup`  | starting with Windows; leftovers of earlier versions                    |
//! | `state`    | what they share                                                         |

mod follow;
mod mini;
mod sessions;
mod startup;
mod state;
mod system;
mod tray;
mod window;

use std::sync::atomic::Ordering;

use crosswire_core::instance::{self, Instance};
use crosswire_core::service;
use tauri::{Emitter, Manager, RunEvent, WindowEvent};

use sessions::stop_all;
use state::AppState;

fn main() {
    // The same exe is also the background service and its (elevated) set-up helper.
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some(service::SERVICE_ARG) => {
            let _ = service::run_dispatcher();
            return;
        }
        Some(service::INSTALL_ARG) | Some(service::UNINSTALL_ARG) => {
            std::process::exit(service::run_helper(&args));
        }
        _ => {}
    }
    tracing_subscriber::fmt()
        .with_env_filter("warn,crosswire_core=info")
        .init();
    // A second copy would fight the first one over the port and the devices. The first may be hidden in the tray, so
    // have it show its window instead.
    let instance = match instance::claim() {
        Instance::First(i) => Some(i),
        Instance::Another(running) => {
            if !startup::launched_in_background() {
                running.show();
            }
            return;
        }
        Instance::Unknown => None,
    };
    // The app takes over from the background service while it runs (they would share the port and devices).
    let _ = service::stop();
    startup::migrate_old_window_data();
    tauri::Builder::default()
        .manage(AppState::default())
        .setup(move |app| {
            startup::migrate_launch_at_login();
            let handle = app.handle().clone();
            follow::watch_focus(handle.clone());
            match tray::build(&handle) {
                Ok(t) => *app.state::<AppState>().tray.lock().unwrap() = Some(t),
                Err(e) => tracing::warn!("no tray icon: {e}"),
            }
            if let Err(e) = mini::build(&handle) {
                tracing::warn!("no mini window: {e}");
            }
            if let Some(i) = instance {
                let handle = handle.clone();
                i.on_show_request(move || window::show_window(&handle));
            }
            window::show_if_page_is_silent(handle);
            Ok(())
        })
        .on_window_event(|window, event| {
            if window.label() == mini::LABEL {
                match event {
                    WindowEvent::Moved(p) => {
                        window.state::<AppState>().mini.lock().unwrap().position = Some((p.x, p.y));
                    }
                    // Alt+F4 on the mini window: hide it for this session, like its own close button.
                    WindowEvent::CloseRequested { api, .. } => {
                        api.prevent_close();
                        let _ = window.emit_to("main", "mini-action", serde_json::json!({ "action": "dismiss" }));
                    }
                    _ => {}
                }
                return;
            }
            match event {
                WindowEvent::CloseRequested { api, .. } => {
                    let state = window.state::<AppState>();
                    if state.close_to_tray.load(Ordering::Relaxed) && state.tray.lock().unwrap().is_some() {
                        api.prevent_close();
                        let _ = window.hide();
                        mini::update(window.app_handle());
                    } else {
                        stop_all(&state);
                        // The hidden mini window would keep the app running otherwise.
                        window.app_handle().exit(0);
                    }
                }
                // Minimised, restored or brought back: the mini window stands in while this one is out of sight.
                WindowEvent::Resized(_) | WindowEvent::Focused(_) => mini::update(window.app_handle()),
                _ => {}
            }
        })
        .invoke_handler(tauri::generate_handler![
            sessions::start_listen,
            sessions::start_phone,
            sessions::start_connect,
            sessions::stop_session,
            sessions::set_muted,
            sessions::set_device,
            sessions::preview_ack,
            sessions::set_latency_mode,
            sessions::set_mic_processing,
            sessions::set_volume,
            sessions::set_lip_sync,
            sessions::test_sound,
            sessions::request_update,
            sessions::run_update,
            follow::set_follow,
            follow::add_connection,
            follow::stop_connection,
            follow::pick_window,
            follow::forget_window,
            follow::follow_state,
            system::list_devices,
            system::list_cameras,
            system::firewall_status,
            system::fix_firewall,
            system::cable_setup_available,
            system::install_cable,
            system::virtual_camera_installed,
            system::newest_release,
            system::open_release_page,
            system::open_website,
            system::device_name,
            system::virtual_machine,
            system::start_discovery,
            system::list_audio_apps,
            system::start_mic_test,
            system::stop_mic_test,
            system::network_check,
            system::peer_mac,
            system::wake_pc,
            system::mic_users,
            system::service_status,
            system::set_service,
            window::fit_window,
            window::grow_window,
            window::window_ready,
            window::show_main,
            mini::set_mini,
            tray::set_close_to_tray,
            tray::set_tray_status,
            tray::set_tray_menu,
            startup::launched_in_background,
            startup::get_launch_at_login,
            startup::set_launch_at_login,
        ])
        .build(tauri::generate_context!())
        .expect("error while running the application")
        .run(|app, event| {
            if let RunEvent::Exit = event {
                mini::save_position(app);
                stop_all(&app.state::<AppState>());
                // Hand back to the background service, if it is turned on.
                if service::status().installed {
                    let _ = service::start();
                }
            }
        });
}
