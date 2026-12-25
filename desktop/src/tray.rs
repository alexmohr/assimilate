// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! The tray icon: a red dot while a backup has failed or is overdue, and a
//! menu that says how the backups stand, starts them and pauses them. What it
//! says is decided in [`desktop_core::tray`].

use std::{sync::OnceLock, time::Duration};

use desktop_core::{
    status::BackupStatusSource,
    tray::{BackupAction, Pause, TrayAction, TrayView},
};
use tauri::{
    AppHandle, Manager, Wry,
    image::Image,
    menu::{Menu, MenuId, MenuItem, PredefinedMenuItem, Submenu},
    tray::TrayIconBuilder,
};
use tokio::sync::Notify;

use crate::app::Desktop;

/// The tray icon's id, for finding it again to show backup status.
const TRAY_ID: &str = "main";

/// How often the tray asks the server how the backups are doing.
const POLL_INTERVAL: Duration = Duration::from_mins(1);
/// The dot's colour (RGBA), the same red the web UI uses for a failure.
const DOT_COLOUR: [u8; 4] = [0xdc, 0x26, 0x26, 0xff];
/// The dot's radius, as a fraction of the icon's width.
const DOT_RADIUS: f32 = 0.22;

/// The tray icon's menu: the entries that change, and what they act on.
pub struct Tray {
    status: MenuItem<Wry>,
    last_backup: MenuItem<Wry>,
    next_backup: MenuItem<Wry>,
    back_up_now: MenuItem<Wry>,
    resume: MenuItem<Wry>,
    /// Set once the local server is up.
    source: OnceLock<BackupStatusSource>,
    /// Tells [`watch`] not to wait for its next look.
    changed: Notify,
}

impl Tray {
    /// Puts the icon and its menu into the tray. `on_menu` gets the id of
    /// each entry picked.
    pub fn build(
        app: &AppHandle,
        on_menu: impl Fn(&AppHandle, &MenuId) + Send + Sync + 'static,
    ) -> tauri::Result<Self> {
        let starting = TrayView::starting();
        let line = |text: &str| MenuItem::new(app, text, false, None::<&str>);
        let entry = |action: TrayAction, text: &str, enabled| {
            MenuItem::with_id(app, action.id(), text, enabled, None::<&str>)
        };
        let status = line(&starting.tooltip)?;
        let last_backup = line(&starting.last_backup)?;
        let next_backup = line(&starting.next_backup)?;
        let back_up_now = entry(
            TrayAction::Backups(BackupAction::BackUpNow),
            starting.back_up_now,
            starting.can_back_up,
        )?;
        let pause = Submenu::new(app, "Pause backups", true)?;
        for choice in Pause::ALL {
            let action = TrayAction::Backups(BackupAction::Pause(choice));
            pause.append(&entry(action, choice.label(), true)?)?;
        }
        let resume = entry(
            TrayAction::Backups(BackupAction::Resume),
            "Resume backups",
            starting.can_resume,
        )?;
        let menu = Menu::with_items(
            app,
            &[
                &entry(TrayAction::Open, "Open Assimilate", true)?,
                &PredefinedMenuItem::separator(app)?,
                &status,
                &last_backup,
                &next_backup,
                &PredefinedMenuItem::separator(app)?,
                &back_up_now,
                &pause,
                &resume,
                &PredefinedMenuItem::separator(app)?,
                &entry(TrayAction::Quit, "Quit Assimilate", true)?,
            ],
        )?;
        let mut icon = TrayIconBuilder::with_id(TRAY_ID)
            .tooltip(&starting.tooltip)
            .menu(&menu)
            .on_menu_event(move |app, event| on_menu(app, event.id()));
        if let Some(image) = app.default_window_icon() {
            icon = icon.icon(image.clone());
        }
        icon.build(app)?;
        Ok(Self {
            status,
            last_backup,
            next_backup,
            back_up_now,
            resume,
            source: OnceLock::new(),
            changed: Notify::new(),
        })
    }

    /// Lets the menu act on the backups `source` knows.
    pub fn connect(&self, source: BackupStatusSource) {
        // There is one start per app, so nothing is ever replaced.
        self.source.get_or_init(|| source);
    }

    /// Starts or pauses backups and has the tray show it. Returns `false` if
    /// that didn't work.
    pub async fn perform(&self, action: BackupAction) -> bool {
        let Some(source) = self.source.get() else {
            tracing::warn!(?action, "the server isn't up yet");
            return false;
        };
        let done = source.perform(action).await;
        self.changed.notify_one();
        if let Err(e) = &done {
            tracing::warn!(?action, error = %e, "the tray could not do what it was asked");
        }
        done.is_ok()
    }

    fn show(&self, view: &TrayView) -> tauri::Result<()> {
        self.status.set_text(&view.tooltip)?;
        self.last_backup.set_text(&view.last_backup)?;
        self.next_backup.set_text(&view.next_backup)?;
        self.back_up_now.set_text(view.back_up_now)?;
        self.back_up_now.set_enabled(view.can_back_up)?;
        self.resume.set_enabled(view.can_resume)
    }
}

/// Keeps the tray icon and its menu current until the app quits.
pub async fn watch(app: AppHandle, source: BackupStatusSource) {
    let Some(normal) = app.default_window_icon().map(owned) else {
        tracing::warn!("the app has no icon, so the tray can't show backup status");
        return;
    };
    let attention = with_dot(&normal);
    let mut shown = None;
    while !app.state::<Desktop>().is_quitting() {
        match source.view().await {
            Ok(view) if shown.as_ref() != Some(&view) => {
                show(
                    &app,
                    if view.attention { &attention } else { &normal },
                    &view,
                );
                shown = Some(view);
            }
            Ok(_) => {}
            // The server may be restarting, or the app quitting: keep
            // showing the last known status rather than guessing.
            Err(e) => tracing::warn!(error = %e, "failed to read the backup status"),
        }
        // Either way it's time to look again.
        let _ = tokio::time::timeout(POLL_INTERVAL, app.state::<Tray>().changed.notified()).await;
    }
}

fn show(app: &AppHandle, icon: &Image<'static>, view: &TrayView) {
    let Some(tray) = app.tray_by_id(TRAY_ID) else {
        return;
    };
    let shown = tray
        .set_icon(Some(icon.clone()))
        .and_then(|()| tray.set_tooltip(Some(&view.tooltip)))
        .and_then(|()| app.state::<Tray>().show(view));
    if let Err(e) = shown {
        tracing::warn!(error = %e, "failed to update the tray icon");
    }
}

/// A copy of `icon` that doesn't borrow from the app.
fn owned(icon: &Image<'_>) -> Image<'static> {
    Image::new_owned(icon.rgba().to_vec(), icon.width(), icon.height())
}

/// `icon` with a red dot in its bottom-right corner.
fn with_dot(icon: &Image<'_>) -> Image<'static> {
    let mut rgba = icon.rgba().to_vec();
    paint_dot(&mut rgba, icon.width());
    Image::new_owned(rgba, icon.width(), icon.height())
}

/// Paints a filled circle into the bottom-right corner of an RGBA image
/// `width` pixels wide, its edge touching the image's right and bottom
/// edges.
fn paint_dot(rgba: &mut [u8], width: u32) {
    let Ok(width_px) = u16::try_from(width) else {
        return;
    };
    let Some(row_len) = usize::from(width_px).checked_mul(4) else {
        return;
    };
    if row_len == 0 {
        return;
    }
    let rows = rgba.len().checked_div(row_len).unwrap_or(0);
    let Ok(rows) = u16::try_from(rows) else {
        return;
    };
    let radius = f32::from(width_px) * DOT_RADIUS;
    let centre_x = f32::from(width_px) - radius;
    let centre_y = f32::from(rows) - radius;
    for (y, row) in (0u16..).zip(rgba.chunks_exact_mut(row_len)) {
        for (x, pixel) in (0u16..).zip(row.as_chunks_mut::<4>().0) {
            // Each pixel is sampled at its centre.
            let dx = f32::from(x) + 0.5 - centre_x;
            let dy = f32::from(y) + 0.5 - centre_y;
            if dx * dx + dy * dy <= radius * radius {
                *pixel = DOT_COLOUR;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CLEAR: [u8; 4] = [0, 0, 0, 0];
    const SIDE: u32 = 32;
    const ROW_BYTES: usize = 32 * 4;

    fn pixel(rgba: &[u8], x: usize, y: usize) -> [u8; 4] {
        let row = rgba.as_chunks::<ROW_BYTES>().0.get(y).unwrap();
        *row.as_chunks::<4>().0.get(x).unwrap()
    }

    #[test]
    fn the_dot_sits_in_the_bottom_right_corner() {
        let mut rgba = vec![0; 32 * 32 * 4];

        paint_dot(&mut rgba, SIDE);

        // The dot's centre is 7 pixels in from each edge (0.22 * 32).
        assert_eq!(pixel(&rgba, 25, 25), DOT_COLOUR);
        assert_eq!(pixel(&rgba, 31, 25), DOT_COLOUR);
        assert_eq!(pixel(&rgba, 0, 0), CLEAR);
        assert_eq!(pixel(&rgba, 31, 0), CLEAR);
        assert_eq!(pixel(&rgba, 0, 31), CLEAR);
        // The corner itself lies outside the circle.
        assert_eq!(pixel(&rgba, 31, 31), CLEAR);
    }

    #[test]
    fn the_rest_of_the_icon_is_untouched() {
        let mut rgba = vec![7; 32 * 32 * 4];

        paint_dot(&mut rgba, SIDE);

        assert_eq!(pixel(&rgba, 4, 4), [7; 4]);
        assert_eq!(pixel(&rgba, 16, 30), [7; 4]);
    }

    #[test]
    fn a_degenerate_image_is_left_alone() {
        let mut empty: Vec<u8> = Vec::new();
        paint_dot(&mut empty, 0);
        assert_eq!(empty, Vec::<u8>::new());
    }
}
