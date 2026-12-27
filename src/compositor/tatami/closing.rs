//! The windows that closed, until the user does not see them anymore. The app takes its content away
//! immediately, so the compositor keeps a picture of the window.

use std::time::Duration;

use anyhow::{Result, anyhow};
use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::damage::OutputDamageTracker;
use smithay::backend::renderer::element::Id;
use smithay::backend::renderer::gles::{GlesRenderer, GlesTexture};
use smithay::backend::renderer::{Bind, Color32F, Offscreen};
use smithay::desktop::Window;
use smithay::utils::Transform;

use super::monitor::{Monitor, Placement, Rect};
use super::motion::Motion;
use super::{State, render};

/// The size of a window at the end, as a part of its full size. It is the same as in niri.
const CLOSE_SIZE: f64 = 0.8;

pub struct Closing {
    window: Window,
    /// The ID of the workspace, and the place in it.
    row: u64,
    rect: Rect,
    floating: bool,
    texture: GlesTexture,
    id: Id,
    /// How much of the window is left, from 1 to 0.
    left: Motion,
}

/// What a screen shows of a closed window at one time.
pub struct View {
    pub rect: Rect,
    pub floating: bool,
    pub texture: GlesTexture,
    pub id: Id,
    pub alpha: f32,
}

/// The visible windows of this list. Removes the windows that are at the end of their movement.
pub fn views(list: &mut Vec<Closing>, monitor: &Monitor<Window>, now: Duration) -> Vec<View> {
    list.retain_mut(|closing| closing.left.settle(now));
    let view = |closing: &Closing| {
        let left = closing.left.value(now);
        Some(View {
            rect: shrunk(monitor.on_output(closing.row, closing.rect, now)?, left),
            floating: closing.floating,
            texture: closing.texture.clone(),
            id: closing.id.clone(),
            alpha: left as f32,
        })
    };
    list.iter().filter_map(view).collect()
}

/// The window becomes smaller toward its center.
fn shrunk(rect: Rect, left: f64) -> Rect {
    rect.part(CLOSE_SIZE + (1.0 - CLOSE_SIZE) * left)
}

/// Draws a window as the user sees it now. The result is `None` if the app has no content.
fn picture(
    renderer: &mut GlesRenderer,
    place: &Placement<Window>,
    scale: f64,
) -> Result<Option<GlesTexture>> {
    let mut parts = Vec::new();
    let size = render::add_only_window(&mut parts, renderer, place, scale);
    if parts.is_empty() || size.w <= 0 || size.h <= 0 {
        return Ok(None);
    }
    let buffer_size = size.to_logical(1).to_buffer(1, Transform::Normal);
    let mut texture: GlesTexture = renderer.create_buffer(Fourcc::Abgr8888, buffer_size)?;
    let mut target = renderer.bind(&mut texture)?;
    let mut changes = OutputDamageTracker::new(size, scale, Transform::Normal);
    changes
        .render_output(renderer, &mut target, 0, &parts, Color32F::TRANSPARENT)
        .map_err(|error| anyhow!("{error}"))?;
    drop(target);
    Ok(Some(texture))
}

impl State {
    /// Keeps a picture of a window that loses its content now, if the user sees the window.
    pub fn keep_picture(&mut self, window: &Window) {
        if self.is_locked() {
            return;
        }
        let now = self.now();
        let place = self.screens.iter_mut().find_map(|screen| {
            let (row, place) = screen.monitor.place_in_workspace(window, now)?;
            Some((screen, row, place))
        });
        let Some((screen, row, place)) = place else {
            return;
        };
        // An app that crashed loses its content first, and its window later.
        if screen.closing.iter().any(|other| other.window == *window) {
            return;
        }
        match picture(self.backend.renderer(), &place, screen.scale()) {
            Ok(Some(texture)) => screen.closing.push(Closing {
                window: window.clone(),
                row,
                rect: place.rect.larger(place.extra, place.zoom),
                floating: place.floating,
                texture,
                id: Id::new(),
                left: Motion::from_to(place.opening, 0.0, 0.0, now),
            }),
            Ok(None) => {}
            Err(error) => tracing::warn!("cannot keep the picture of a window: {error:#}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_closed_window_gets_smaller_at_its_center() {
        let rect = Rect {
            x: 100.0,
            y: 50.0,
            width: 400.0,
            height: 200.0,
        };
        assert_eq!(shrunk(rect, 1.0), rect);
        let end = shrunk(rect, 0.0);
        assert!((end.x - 140.0).abs() < 0.01 && (end.y - 70.0).abs() < 0.01);
        assert!((end.width - 320.0).abs() < 0.01 && (end.height - 160.0).abs() < 0.01);
    }
}
