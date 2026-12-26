//! The surfaces that are not windows: the bar, the Launchpad, and the wallpaper.
//!
//! The order from front to back is: overlay, top, the windows, bottom, background. The rules for the
//! keyboard are the same as in niri 26.04.

use smithay::backend::renderer::utils::with_renderer_surface_state;
use smithay::desktop::{LayerSurface, WindowSurfaceType, layer_map_for_output};
use smithay::output::Output;
use smithay::reexports::wayland_server::protocol::wl_output::WlOutput;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{IsAlive, Logical, Point};
use smithay::wayland::compositor::{get_parent, with_states};
use smithay::wayland::shell::wlr_layer::{
    KeyboardInteractivity, Layer, LayerSurface as Handle, LayerSurfaceData, WlrLayerShellHandler,
    WlrLayerShellState,
};
use smithay::wayland::shell::xdg::PopupSurface;

use super::workspace::DEFAULT_WIDTH;
use super::{State, send_scale};

/// The layers in front of the windows, from front to back.
pub const FRONT: [Layer; 2] = [Layer::Overlay, Layer::Top];
/// The layers behind the windows.
pub const BACK: [Layer; 2] = [Layer::Bottom, Layer::Background];

/// A layer surface on a screen, and the position of its corner.
#[derive(Debug, Clone)]
pub struct LayerPlace {
    pub surface: LayerSurface,
    pub corner: Point<i32, Logical>,
}

/// The surfaces on these layers. The first one is in front of the others.
pub fn layers_on(output: &Output, layers: &[Layer]) -> Vec<LayerPlace> {
    let map = layer_map_for_output(output);
    let surfaces = layers.iter().flat_map(|layer| map.layers_on(*layer).rev());
    let places = surfaces.filter_map(|surface| {
        Some(LayerPlace {
            surface: surface.clone(),
            corner: map.layer_geometry(surface)?.loc,
        })
    });
    places.collect()
}

/// The surface that has no parent.
pub fn root_of(surface: &WlSurface) -> WlSurface {
    let mut root = surface.clone();
    while let Some(parent) = get_parent(&root) {
        root = parent;
    }
    root
}

fn has_content(surface: &LayerSurface) -> bool {
    let surface = surface.wl_surface();
    with_renderer_surface_state(surface, |state| state.buffer().is_some()).unwrap_or_default()
}

fn interactivity(surface: &LayerSurface) -> KeyboardInteractivity {
    surface.cached_state().keyboard_interactivity
}

impl State {
    /// The layer surface with this Wayland surface, and the index of its screen.
    pub fn layer(&self, surface: &WlSurface) -> Option<(usize, LayerPlace)> {
        self.screens.iter().enumerate().find_map(|(index, screen)| {
            let map = layer_map_for_output(&screen.output);
            let layer = map.layer_for_surface(surface, WindowSurfaceType::TOPLEVEL)?;
            let place = LayerPlace {
                surface: layer.clone(),
                corner: map.layer_geometry(layer)?.loc,
            };
            Some((index, place))
        })
    }

    /// The layer surface that gets the keyboard, and not the focused window.
    pub fn layer_with_keyboard(&self, person: usize) -> Option<LayerSurface> {
        let person = &self.people[person];
        let output = &self.screens[person.screen].output;
        let clicked = |surface: &LayerSurface| Some(surface) == person.layer.as_ref();
        let mut front = self.screens[person.screen].front_layers().iter();
        let front = front.find_map(|layer| {
            let surfaces = layers_on(output, &[*layer]);
            let surfaces = || surfaces.iter().map(|place| &place.surface);
            let is_exclusive = |surface: &&LayerSurface| {
                interactivity(surface) == KeyboardInteractivity::Exclusive && has_content(surface)
            };
            let exclusive = surfaces().find(is_exclusive);
            exclusive
                .or_else(|| surfaces().find(|surface| clicked(surface)))
                .cloned()
        });
        front.or_else(|| {
            let mut back = layers_on(output, &BACK).into_iter();
            back.find(|place| clicked(&place.surface) && !self.is_overview())
                .map(|place| place.surface)
        })
    }

    /// The surface of a bar or a menu at this position, and the position of its corner.
    pub fn layer_at(
        &self,
        position: Point<f64, Logical>,
        layers: &[Layer],
    ) -> Option<(LayerSurface, WlSurface, Point<f64, Logical>)> {
        if self.is_locked() {
            return None;
        }
        let screen = &self.screens[self.screen_at(position)?];
        let is_visible = |layer: &&Layer| **layer != Layer::Top || !screen.monitor.is_filled();
        let layers: Vec<_> = layers.iter().filter(is_visible).copied().collect();
        let places = layers_on(&screen.output, &layers).into_iter();
        let mut places = places.filter(|place| has_content(&place.surface));
        places.find_map(|place| {
            let corner = screen.position + place.corner.to_f64();
            let inside = position - corner;
            let (surface, offset) = place
                .surface
                .surface_under(inside, WindowSurfaceType::ALL)?;
            Some((place.surface, surface, corner + offset.to_f64()))
        })
    }

    /// Gives the keyboard to a layer surface after a click, if the surface wants it.
    pub fn click_layer(&mut self, person: usize, surface: Option<LayerSurface>) {
        let surface =
            surface.filter(|surface| interactivity(surface) != KeyboardInteractivity::None);
        if self.people[person].layer != surface {
            self.people[person].layer = surface;
            self.update_windows();
        }
    }

    /// Finds the positions of the layer surfaces again after a change on this screen.
    pub fn arrange_layers(&mut self, index: usize) {
        let screen = &mut self.screens[index];
        let (area, size) = {
            let mut map = layer_map_for_output(&screen.output);
            map.arrange();
            for layer in map.layers() {
                layer.with_surfaces(|surface, data| send_scale(&screen.output, surface, data));
            }
            (map.non_exclusive_zone().to_f64(), screen.size())
        };
        let top = area.loc.y.max(0.0);
        let bottom = (size.h - area.loc.y - area.size.h).max(0.0);
        // The apps get whole numbers, so a small difference is not a bar.
        let bottom = if bottom < 1.0 { 0.0 } else { bottom };
        screen.monitor.set_bars(top, bottom);
        for person in &mut self.people {
            person.layer.take_if(|layer| {
                !layer.alive()
                    || !has_content(layer)
                    || interactivity(layer) == KeyboardInteractivity::None
            });
        }
    }

    /// Handles new content of a layer surface.
    pub fn commit_layer(&mut self, surface: &WlSurface) {
        let Some((screen, place)) = self.layer(surface) else {
            return;
        };
        let layer = place.surface;
        let is_configured = with_states(surface, |states| {
            let data = states.data_map.get::<LayerSurfaceData>();
            let data = data.and_then(|data| data.lock().ok());
            data.is_some_and(|data| data.initial_configure_sent)
        });
        let is_visible = has_content(&layer);
        let was_visible = self.visible_layers.contains(&layer);
        if is_visible && !was_visible {
            self.visible_layers.push(layer.clone());
            if interactivity(&layer) == KeyboardInteractivity::OnDemand {
                self.people[0].layer = Some(layer.clone());
            }
        } else if !is_visible {
            self.visible_layers.retain(|other| *other != layer);
        }
        self.arrange_layers(screen);
        if !is_configured {
            layer.layer_surface().send_configure();
            return;
        }
        // Many programs draw new content often, and most of it changes only the picture.
        let keyboard = self.layer_with_keyboard(0);
        let sizes = self
            .screens
            .iter()
            .map(|screen| screen.monitor.new_size(DEFAULT_WIDTH));
        let change = (sizes.collect(), keyboard);
        if is_visible != was_visible || self.last_layers.as_ref() != Some(&change) {
            self.last_layers = Some(change);
            self.update_windows();
            self.update_pointer(0);
        }
    }

    /// Closes the bars of a removed screen.
    pub fn close_layers(&mut self, output: &Output) {
        let mut map = layer_map_for_output(output);
        let layers: Vec<_> = map.layers().cloned().collect();
        for layer in layers {
            layer.layer_surface().send_close();
            map.unmap_layer(&layer);
            self.visible_layers.retain(|other| *other != layer);
        }
    }
}

impl WlrLayerShellHandler for State {
    fn shell_state(&mut self) -> &mut WlrLayerShellState {
        &mut self.protocols.layer_shell
    }

    fn new_layer_surface(
        &mut self,
        surface: Handle,
        output: Option<WlOutput>,
        _: Layer,
        namespace: String,
    ) {
        let screen = match &output {
            Some(output) => Output::from_resource(output).and_then(|output| {
                let mut screens = self.screens.iter();
                screens.position(|screen| screen.output == output)
            }),
            None => Some(self.people[0].screen),
        };
        let Some(screen) = screen.filter(|screen| self.screens[*screen].is_connected) else {
            // The user removed the display.
            surface.send_close();
            return;
        };
        let output = &self.screens[screen].output;
        let root = surface.wl_surface().clone();
        with_states(&root, |data| send_scale(output, &root, data));
        let surface = LayerSurface::new(surface, namespace);
        if let Err(error) = layer_map_for_output(output).map_layer(&surface) {
            tracing::warn!("cannot show a surface: {error}");
        }
    }

    fn layer_destroyed(&mut self, surface: Handle) {
        // The Wayland surface can be gone already.
        let found = self.screens.iter().enumerate().find_map(|(index, screen)| {
            let map = layer_map_for_output(&screen.output);
            let mut layers = map.layers();
            let layer = layers.find(|layer| *layer.layer_surface() == surface)?;
            Some((index, layer.clone()))
        });
        let Some((screen, layer)) = found else {
            return;
        };
        layer_map_for_output(&self.screens[screen].output).unmap_layer(&layer);
        self.visible_layers.retain(|other| *other != layer);
        self.last_layers = None;
        self.arrange_layers(screen);
        self.update_windows();
        self.update_pointer(0);
    }

    fn new_popup(&mut self, _: Handle, popup: PopupSurface) {
        self.place_popup(&popup.into());
    }
}

smithay::delegate_layer_shell!(State);
