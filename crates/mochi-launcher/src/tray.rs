//! The tray icon and its menu, rebuilt from `menu_model` whenever the backend state changes.
//! The fallback panel shows the same items and runs the same actions.

use mochi_launcher_core::model::{menu_model, MenuModel};
use tauri::image::Image;
use tauri::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
use tauri::{include_image, AppHandle, Manager};

use crate::app::{self, lock, AppState};
use crate::panel;
use crate::settings_window;
use crate::updater;
use crate::windows;

const TRAY_ID: &str = "main";
const TOOLTIP: &str = "MochiPrep";
const TOOLTIP_ARMED: &str = "MochiPrep — real account armed";

const OPEN: &str = "open";
const RESTART: &str = "restart";
const DISARM: &str = "disarm";
const TERMS: &str = "terms";
const SETTINGS: &str = "settings";
const QUIT: &str = "quit";
const UPDATE_PREFIX: &str = "update:";
const RETRY_UPDATE: &str = "retry_update";

fn icon(armed: bool) -> Image<'static> {
    if armed {
        include_image!("icons/tray-armed.png")
    } else {
        include_image!("icons/tray.png")
    }
}

pub fn current_model(app: &AppHandle) -> (MenuModel, Option<String>) {
    let state = app.state::<AppState>();
    let backend = lock(&state.state).clone();
    let snapshot = lock(&state.snapshot).snapshot().cloned();
    let updates = lock(&state.update);
    let update = updates.offer();
    let mut model = menu_model(
        &backend,
        snapshot.as_ref(),
        update.as_ref().map(|(offer, _)| offer),
    );
    let action = if updates.can_retry_check() {
        model.update_label = Some("Retry update check".into());
        Some(RETRY_UPDATE.into())
    } else {
        update.map(|(_, id)| format!("{UPDATE_PREFIX}{id}"))
    };
    (model, action)
}

fn build_menu(
    app: &AppHandle,
    model: &MenuModel,
    update_action: Option<&str>,
) -> tauri::Result<Menu<tauri::Wry>> {
    let menu = Menu::new(app)?;
    menu.append(&MenuItem::with_id(
        app,
        "status",
        &model.status_label,
        false,
        None::<&str>,
    )?)?;
    if let Some(armed) = &model.armed_label {
        menu.append(&MenuItem::with_id(
            app,
            "armed",
            armed,
            false,
            None::<&str>,
        )?)?;
    }
    if let Some((update, action)) = model.update_label.as_ref().zip(update_action) {
        menu.append(&MenuItem::with_id(app, action, update, true, None::<&str>)?)?;
    }
    menu.append(&PredefinedMenuItem::separator(app)?)?;
    menu.append(&MenuItem::with_id(
        app,
        OPEN,
        "Open interface",
        model.can_open_interface,
        None::<&str>,
    )?)?;
    menu.append(&MenuItem::with_id(
        app,
        RESTART,
        "Restart backend",
        true,
        None::<&str>,
    )?)?;
    menu.append(&MenuItem::with_id(
        app,
        DISARM,
        "Disarm all",
        model.can_disarm_all,
        None::<&str>,
    )?)?;
    menu.append(&PredefinedMenuItem::separator(app)?)?;
    menu.append(&MenuItem::with_id(
        app,
        TERMS,
        "Risk & disclaimer…",
        true,
        None::<&str>,
    )?)?;
    menu.append(&MenuItem::with_id(
        app,
        SETTINGS,
        "Settings…",
        true,
        None::<&str>,
    )?)?;
    menu.append(&MenuItem::with_id(app, QUIT, "Quit", true, None::<&str>)?)?;
    Ok(menu)
}

pub fn create(app: &AppHandle) -> tauri::Result<()> {
    let (model, update_action) = current_model(app);
    TrayIconBuilder::with_id(TRAY_ID)
        .icon(icon(false))
        .tooltip(TOOLTIP)
        .menu(&build_menu(app, &model, update_action.as_deref())?)
        // Left click opens the interface, as most tray apps do; the menu is on the right button.
        // Linux trays ignore both: there a click always shows the menu, which has Open.
        .show_menu_on_left_click(false)
        .on_tray_icon_event(on_tray_icon_event)
        .on_menu_event(on_menu_event)
        .build(app)?;
    Ok(())
}

/// Rebuilds the menu and swaps the icon so an armed real account is visible without opening
/// the menu, and updates the fallback panel if that is shown instead. Failures are ignored: the
/// next state change rebuilds it again.
///
/// Callers run on several threads. Reading the model and publishing it both happen in one task
/// on the main thread, which runs its tasks one at a time: every change queues a task that reads
/// the state when it runs, so the last task always publishes the latest state and an older read
/// can never land after it.
pub fn refresh_menu(app: &AppHandle) {
    let handle = app.clone();
    let _ = app.run_on_main_thread(move || publish_menu(&handle));
}

fn publish_menu(app: &AppHandle) {
    let (model, update_action) = current_model(app);
    panel::refresh_panel(app, &model, update_action.clone());
    let Some(tray) = app.tray_by_id(TRAY_ID) else {
        return;
    };
    if let Ok(menu) = build_menu(app, &model, update_action.as_deref()) {
        let _ = tray.set_menu(Some(menu));
    }
    let armed = model.armed_label.is_some();
    let _ = tray.set_icon(Some(icon(armed)));
    let _ = tray.set_tooltip(Some(if armed { TOOLTIP_ARMED } else { TOOLTIP }));
}

/// A left click opens (or brings forward) the interface. It acts on release, since a press and
/// its release both arrive as clicks. While the backend is not running there is nothing to open
/// and the click does nothing; the menu says why.
fn on_tray_icon_event(tray: &TrayIcon, event: TrayIconEvent) {
    if let TrayIconEvent::Click {
        button: MouseButton::Left,
        button_state: MouseButtonState::Up,
        ..
    } = event
    {
        run_action(tray.app_handle(), OPEN);
    }
}

fn on_menu_event(app: &AppHandle, event: MenuEvent) {
    run_action(app, event.id().as_ref());
}

/// Runs a tray item by its id; the panel's buttons use the same ids.
pub fn run_action(app: &AppHandle, action: &str) {
    let handle = app.clone();
    if let Some(candidate) = action.strip_prefix(UPDATE_PREFIX) {
        let candidate = candidate.to_owned();
        tauri::async_runtime::spawn(async move {
            if let Err(error) = updater::apply_update(&handle, &candidate).await {
                app::show_error(&handle, "Update unavailable", &error);
            }
        });
        return;
    }
    match action {
        SETTINGS => settings_window::open_settings(app),
        OPEN => windows::open_interface(app),
        TERMS => windows::open_terms(app),
        RESTART => {
            tauri::async_runtime::spawn(async move { app::restart(&handle).await });
        }
        DISARM => {
            tauri::async_runtime::spawn(async move { app::disarm_all(&handle).await });
        }
        QUIT => {
            tauri::async_runtime::spawn(async move { app::quit(&handle).await });
        }
        RETRY_UPDATE => {
            if let Err(error) = updater::refresh(app) {
                app::show_error(app, "Update unavailable", &error);
            }
        }
        _ => {}
    }
}
