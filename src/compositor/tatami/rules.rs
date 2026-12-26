//! The windows that open floating, and their first size. The rules are the same as in niri.

use smithay::desktop::Window;
use smithay::wayland::compositor::with_states;
use smithay::wayland::shell::xdg::SurfaceCachedState;

use super::control::names;
use crate::action::{LAZYGIT_APP_ID_PREFIX, LAZYGIT_HEIGHT, LAZYGIT_WIDTH};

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
        || is_lazygit(&app_id)
        || is_part_of_browser(&app_id, &title)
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
