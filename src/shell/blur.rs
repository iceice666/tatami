//! Asks the compositor whether it blurs the things behind a surface.

use anyhow::Result;
use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::{Connection, Dispatch, QueueHandle, WEnum};
use wayland_protocols::ext::background_effect::v1::client::ext_background_effect_manager_v1::{
    Capability, Event, ExtBackgroundEffectManagerV1,
};

/// Whether the glass of the shell gets a blur behind it. Without a blur, the glass must be more
/// opaque.
pub fn is_available() -> bool {
    ask().unwrap_or_else(|error| {
        tracing::debug!("cannot ask the compositor for the blur: {error:#}");
        false
    })
}

fn ask() -> Result<bool> {
    let connection = Connection::connect_to_env()?;
    let (globals, mut queue) = registry_queue_init::<Answer>(&connection)?;
    let handle = queue.handle();
    // A compositor without the protocol has no blur.
    let manager = globals.bind::<ExtBackgroundEffectManagerV1, _, _>(&handle, 1..=1, ());
    if manager.is_err() {
        return Ok(false);
    }
    let mut answer = Answer::default();
    // The compositor sends its abilities immediately.
    queue.roundtrip(&mut answer)?;
    Ok(answer.has_blur)
}

#[derive(Default)]
struct Answer {
    has_blur: bool,
}

impl Dispatch<ExtBackgroundEffectManagerV1, ()> for Answer {
    fn event(
        answer: &mut Self,
        _: &ExtBackgroundEffectManagerV1,
        event: Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let Event::Capabilities {
            flags: WEnum::Value(abilities),
        } = event
        {
            answer.has_blur = abilities.contains(Capability::Blur);
        }
    }
}

impl Dispatch<WlRegistry, GlobalListContents> for Answer {
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
