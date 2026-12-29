//! Where a new window opens, and its first size. The rules are the same as in niri.

use smithay::desktop::Window;
use smithay::wayland::compositor::with_states;
use smithay::wayland::shell::xdg::SurfaceCachedState;

use super::control::names;
use super::workspace::DEFAULT_WIDTH;
use crate::action::{HOME_WORKSPACE, LAZYGIT_APP_ID_PREFIX, LAZYGIT_HEIGHT, LAZYGIT_WIDTH};
use crate::shell::chooser;

fn is_lazygit(app_id: &str) -> bool {
    app_id.starts_with(LAZYGIT_APP_ID_PREFIX)
}

/// Small windows of the browser that belong to a different window.
fn is_part_of_browser(app_id: &str, title: &str) -> bool {
    let is_video = title
        .to_lowercase()
        .replace('-', " ")
        .eq("picture in picture");
    is_video || (app_id == "helium" && title.starts_with("Extension:"))
}

pub fn opens_floating(window: &Window) -> bool {
    let Some(toplevel) = window.toplevel() else {
        return false;
    };
    let (app_id, title) = names(window);
    let (app_id, title) = (app_id.unwrap_or_default(), title.unwrap_or_default());
    let has_fixed_height = with_states(toplevel.wl_surface(), |states| {
        let mut sizes = states.cached_state.get::<SurfaceCachedState>();
        let sizes = sizes.current();
        sizes.min_size.h > 0 && sizes.min_size.h == sizes.max_size.h
    });
    // A window with a parent is normally a dialog.
    toplevel.parent().is_some()
        || has_fixed_height
        // An X11 app does not give its window to the file chooser.
        || app_id == chooser::APP_ID
        || is_lazygit(&app_id)
        || is_part_of_browser(&app_id, &title)
}

/// The name of the workspace where the windows of an app always open.
pub fn workspace(window: &Window) -> Option<&'static str> {
    let app_id = names(window).0.unwrap_or_default();
    let is_at_home = matches!(&*app_id, "helium" | "equibop" | "org.equicord.equibop");
    is_at_home.then_some(HOME_WORKSPACE)
}

/// The first width of a window that is not floating, as a part of the screen.
pub fn width(window: &Window) -> f64 {
    match names(window).0.as_deref() {
        Some("org.gnome.Nautilus") => 1.0 / 3.0,
        _ => DEFAULT_WIDTH,
    }
}

/// The first size of a floating window, as parts of the free space. The other apps decide it.
pub fn first_size(window: &Window) -> Option<(f64, f64)> {
    let app_id = names(window).0.unwrap_or_default();
    is_lazygit(&app_id).then_some((LAZYGIT_WIDTH / 100.0, LAZYGIT_HEIGHT / 100.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_windows_of_the_browser_float() {
        assert!(is_part_of_browser("helium", "Picture-in-Picture"));
        assert!(is_part_of_browser("firefox", "Picture in picture"));
        assert!(is_part_of_browser("helium", "Extension: (Bitwarden)"));
        assert!(!is_part_of_browser("com.mitchellh.ghostty", "Extension: x"));
        assert!(!is_part_of_browser("helium", "What is picture-in-picture?"));
    }
}
