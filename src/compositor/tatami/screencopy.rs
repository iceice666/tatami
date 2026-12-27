//! The protocol `wlr-screencopy`. Programs like `grim` and `wf-recorder` use it to copy a screen.
//!
//! The steps are the same as in niri 26.04 (`protocols/screencopy.rs`). Copyright: Ivan
//! Molodetskikh and the niri contributors, GPL-3.0-or-later.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, ensure};
use smithay::backend::allocator::dmabuf::Dmabuf;
use smithay::backend::allocator::{Buffer as _, Fourcc};
use smithay::backend::renderer::damage::OutputDamageTracker;
use smithay::backend::renderer::element::RenderElementStates;
use smithay::backend::renderer::element::utils::RelocateRenderElement;
use smithay::backend::renderer::gles::{GlesRenderer, GlesTexture};
use smithay::backend::renderer::sync::SyncPoint;
use smithay::backend::renderer::{Bind, Color32F, ExportMem, Offscreen};
use smithay::output::Output;
use smithay::reexports::calloop::generic::Generic;
use smithay::reexports::calloop::{Interest, Mode, PostAction};
use smithay::reexports::wayland_protocols_wlr::screencopy::v1::server::zwlr_screencopy_frame_v1::{
    Error as FrameError, Flags, Request as FrameRequest, ZwlrScreencopyFrameV1,
};
use smithay::reexports::wayland_protocols_wlr::screencopy::v1::server::zwlr_screencopy_manager_v1::{
    Request, ZwlrScreencopyManagerV1,
};
use smithay::reexports::wayland_server::backend::ClientId;
use smithay::reexports::wayland_server::protocol::wl_buffer::WlBuffer;
use smithay::reexports::wayland_server::protocol::wl_shm::Format;
use smithay::reexports::wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource,
};
use smithay::utils::{Logical, Physical, Point, Rectangle, Size, Transform};
use smithay::wayland::{dmabuf, shm};

use super::State;
use super::agent::is_user;
use super::picture::{Picture, draw_to_buffer};
use super::render::Part;

const VERSION: u32 = 3;
const FORMAT: Fourcc = Fourcc::Xrgb8888;

/// The changes since the last copy of a program.
type Changes = Arc<Mutex<OutputDamageTracker>>;

/// What the program wants to copy.
#[derive(Clone)]
struct Area {
    output: Output,
    corner: Point<i32, Physical>,
    /// The size of the buffer.
    size: Size<i32, Physical>,
    has_pointer: bool,
}

/// The data of a frame. There is no area if the frame failed.
pub struct Frame {
    area: Option<Area>,
    changes: Changes,
    is_used: AtomicBool,
}

enum Target {
    Gpu(Dmabuf),
    Memory(WlBuffer),
}

/// A copy that the compositor must make.
pub struct Copy {
    area: Area,
    changes: Changes,
    frame: ZwlrScreencopyFrameV1,
    target: Target,
    is_ready: bool,
}

impl Drop for Copy {
    fn drop(&mut self) {
        if !self.is_ready {
            self.frame.failed();
        }
    }
}

pub fn share_screens(display: &DisplayHandle) {
    display.create_global::<State, ZwlrScreencopyManagerV1, _>(VERSION, ());
}

impl Area {
    fn new(output: &Output, region: Option<Rectangle<i32, Logical>>, pointer: i32) -> Option<Self> {
        let size = output.current_mode()?.size;
        let transform = output.current_transform();
        let screen = transform.transform_size(size);
        let (corner, size) = match region {
            None => (Point::default(), size),
            Some(region) => {
                let scale = output.current_scale().fractional_scale();
                let region = region.to_physical_precise_round(scale);
                let region = Rectangle::from_size(screen).intersection(region)?;
                let buffer = transform.invert().transform_rect_in(region, &screen);
                (region.loc, buffer.size)
            }
        };
        (!size.is_empty()).then(|| Self {
            output: output.clone(),
            corner,
            size,
            has_pointer: pointer != 0,
        })
    }
}

impl Copy {
    /// Copies the screen. Returns `None` if the program waits for a change, and there is none.
    fn draw(
        &self,
        renderer: &mut GlesRenderer,
        picture: Picture,
        must_change: bool,
    ) -> Result<Option<Option<SyncPoint>>> {
        let output = &self.area.output;
        let scale = output.current_scale().fractional_scale();
        let transform = output.current_transform();
        let mut parts = picture.parts;
        if !self.area.has_pointer {
            parts.drain(..picture.pointer_parts);
        }
        let background = picture.background;

        let mut changes = self.changes.lock().unwrap();
        let mode = (self.area.size, scale.into(), transform);
        if changes.mode().try_into().ok() != Some(mode) {
            *changes = OutputDamageTracker::new(self.area.size, scale, transform);
        }
        let (damage, states) = changes
            .damage_output(1, &parts)
            .map_err(|error| anyhow!("{error}"))?;
        if must_change {
            let Some(damage) = damage else {
                return Ok(None);
            };
            let size = transform.transform_size(self.area.size).to_logical(1);
            for rect in damage {
                let rect = rect.to_logical(1).to_buffer(1, transform.invert(), &size);
                let [x, y, width, height] =
                    [rect.loc.x, rect.loc.y, rect.size.w, rect.size.h].map(|value| value as u32);
                self.frame.damage(x, y, width, height);
            }
        }
        let result = match &self.target {
            Target::Gpu(buffer) => {
                draw_to_buffer(renderer, &mut changes, buffer, &parts, background, states).map(Some)
            }
            Target::Memory(buffer) => {
                draw_to_memory(renderer, &mut changes, buffer, &parts, background, states)
                    .map(|()| None)
            }
        };
        if result.is_err() {
            // The next copy must be complete.
            *changes = OutputDamageTracker::new((0, 0), 1.0, Transform::Normal);
        }
        result.map(Some)
    }

    fn send(mut self, time: Duration) {
        self.frame.flags(Flags::empty());
        let seconds = time.as_secs();
        self.frame
            .ready((seconds >> 32) as u32, seconds as u32, time.subsec_nanos());
        self.is_ready = true;
    }
}

fn draw_to_memory(
    renderer: &mut GlesRenderer,
    changes: &mut OutputDamageTracker,
    buffer: &WlBuffer,
    parts: &[RelocateRenderElement<Part>],
    background: Color32F,
    states: RenderElementStates,
) -> Result<()> {
    let result = shm::with_buffer_contents_mut(buffer, |memory, length, data| {
        let size = Size::from((data.width, data.height));
        let mut texture: GlesTexture = renderer.create_buffer(FORMAT, size)?;
        let mut target = renderer.bind(&mut texture)?;
        changes
            .render_output_with_states(renderer, &mut target, 0, parts, background, states)
            .map_err(|error| anyhow!("{error}"))?;
        let all = Rectangle::from_size(size);
        let picture = renderer.copy_framebuffer(&target, all, FORMAT)?;
        let pixels = renderer.map_texture(&picture)?;
        ensure!(pixels.len() == length, "the buffer has a wrong size");
        // SAFETY: the memory of the program has `length` bytes, which is also the size of `pixels`.
        unsafe { std::ptr::copy_nonoverlapping(pixels.as_ptr(), memory, length) };
        Ok(())
    });
    result.context("the program removed the buffer")?
}

impl State {
    fn copy(&mut self, copy: Copy, must_change: bool) {
        let mut screens = self.screens.iter();
        let Some(index) = screens.position(|screen| screen.output == copy.area.output) else {
            return;
        };
        let picture = self.screen_picture(index, copy.area.corner);
        let result = copy.draw(self.backend.renderer(), picture, must_change);
        let sync = match result {
            Ok(Some(sync)) => sync,
            Ok(None) => return self.copies.push(copy),
            Err(error) => return tracing::warn!("cannot copy the screen: {error:#}"),
        };
        let time = self.now();
        let Some(fence) = sync.and_then(|sync| sync.export()) else {
            return copy.send(time);
        };
        // The program gets the buffer when the GPU is ready.
        let source = Generic::new(fence, Interest::READ, Mode::OneShot);
        let mut copy = Some(copy);
        let result = self.events.insert_source(source, move |_, _, _| {
            if let Some(copy) = copy.take() {
                copy.send(time);
            }
            Ok(PostAction::Remove)
        });
        if let Err(error) = result {
            tracing::warn!("cannot wait for the GPU: {error}");
        }
    }

    /// Makes the copies that wait for a change on this screen.
    pub fn copy_changes(&mut self, index: usize) {
        let output = self.screens[index].output.clone();
        let copies = std::mem::take(&mut self.copies);
        for copy in copies {
            if copy.area.output == output {
                self.copy(copy, true);
            } else {
                self.copies.push(copy);
            }
        }
    }

    /// The programs cannot copy a removed screen.
    pub fn cancel_copies(&mut self, output: &Output) {
        self.copies.retain(|copy| copy.area.output != *output);
    }
}

impl GlobalDispatch<ZwlrScreencopyManagerV1, ()> for State {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        manager: New<ZwlrScreencopyManagerV1>,
        (): &(),
        data: &mut DataInit<'_, Self>,
    ) {
        let changes = OutputDamageTracker::new((0, 0), 1.0, Transform::Normal);
        data.init(manager, Arc::new(Mutex::new(changes)));
    }

    /// An agent must not see the screens of the user.
    fn can_view(client: Client, (): &()) -> bool {
        is_user(&client)
    }
}

impl Dispatch<ZwlrScreencopyManagerV1, Changes> for State {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &ZwlrScreencopyManagerV1,
        request: Request,
        changes: &Changes,
        _: &DisplayHandle,
        data: &mut DataInit<'_, Self>,
    ) {
        let (frame, pointer, output, region) = match request {
            Request::CaptureOutput {
                frame,
                overlay_cursor,
                output,
            } => (frame, overlay_cursor, output, None),
            Request::CaptureOutputRegion {
                frame,
                overlay_cursor,
                output,
                x,
                y,
                width,
                height,
            } => {
                // `Size` does not accept negative numbers.
                let size = (width.max(0), height.max(0));
                let region = Rectangle::new((x, y).into(), size.into());
                (frame, overlay_cursor, output, Some(region))
            }
            _ => return,
        };
        let output = Output::from_resource(&output);
        let area = output.and_then(|output| Area::new(&output, region, pointer));
        let size = area.as_ref().map(|area| area.size);
        let state = Frame {
            area,
            changes: changes.clone(),
            is_used: AtomicBool::new(false),
        };
        let frame = data.init(frame, state);
        let Some(size) = size else {
            frame.failed();
            return;
        };
        let (width, height) = (size.w as u32, size.h as u32);
        frame.buffer(Format::Xrgb8888, width, height, width * 4);
        if frame.version() >= 3 {
            frame.linux_dmabuf(FORMAT as u32, width, height);
            frame.buffer_done();
        }
    }
}

impl Dispatch<ZwlrScreencopyFrameV1, Frame> for State {
    fn request(
        state: &mut Self,
        _: &Client,
        frame: &ZwlrScreencopyFrameV1,
        request: FrameRequest,
        data: &Frame,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        let (buffer, must_change) = match request {
            FrameRequest::Copy { buffer } => (buffer, false),
            FrameRequest::CopyWithDamage { buffer } => (buffer, true),
            _ => return,
        };
        let Some(area) = data.area.clone() else {
            return;
        };
        if data.is_used.swap(true, Ordering::SeqCst) {
            frame.post_error(FrameError::AlreadyUsed, "the frame has a copy already");
            return;
        }
        let Some(target) = target(&buffer, area.size) else {
            frame.post_error(FrameError::InvalidBuffer, "the buffer does not fit");
            return;
        };
        let copy = Copy {
            changes: data.changes.clone(),
            frame: frame.clone(),
            target,
            is_ready: false,
            area,
        };
        if must_change {
            state.backend.request_redraw(Some(&copy.area.output));
            state.copies.push(copy);
        } else {
            state.copy(copy, false);
        }
    }

    fn destroyed(state: &mut Self, _: ClientId, frame: &ZwlrScreencopyFrameV1, _: &Frame) {
        state.copies.retain(|copy| copy.frame != *frame);
    }
}

/// The buffer of the program, if it has the correct size and format.
fn target(buffer: &WlBuffer, size: Size<i32, Physical>) -> Option<Target> {
    if let Ok(buffer) = dmabuf::get_dmabuf(buffer) {
        let has_size = (buffer.width(), buffer.height()) == (size.w as u32, size.h as u32);
        let fits = buffer.format().code == FORMAT && has_size;
        return fits.then(|| Target::Gpu(buffer.clone()));
    }
    let fits = shm::with_buffer_contents(buffer, |_, length, data| {
        data.offset == 0
            && data.format == Format::Xrgb8888
            && (data.width, data.height) == (size.w, size.h)
            && data.stride == size.w * 4
            && length == data.stride as usize * data.height as usize
    });
    fits.unwrap_or(false)
        .then(|| Target::Memory(buffer.clone()))
}

#[cfg(test)]
mod tests {
    use smithay::output::{Mode, PhysicalProperties, Scale, Subpixel};

    use super::*;

    #[test]
    fn a_region_stays_on_the_screen() {
        let about = PhysicalProperties {
            size: (0, 0).into(),
            subpixel: Subpixel::Unknown,
            make: String::new(),
            model: String::new(),
            serial_number: String::new(),
        };
        let output = Output::new("test".into(), about);
        let area = |x, y, width, height| {
            let region = Rectangle::new((x, y).into(), (width, height).into());
            let area = Area::new(&output, Some(region), 0)?;
            Some(((area.corner.x, area.corner.y), (area.size.w, area.size.h)))
        };
        assert_eq!(area(0, 0, 10, 10), None);
        let mode = Mode {
            size: (2256, 1504).into(),
            refresh: 60_000,
        };
        output.change_current_state(Some(mode), None, Some(Scale::Fractional(1.5)), None);
        assert_eq!(area(10, 20, 100, 200), Some(((15, 30), (150, 300))));
        assert_eq!(area(-10, 0, 20, 10), Some(((0, 0), (15, 15))));
        assert_eq!(area(1500, 1000, 100, 100), Some(((2250, 1500), (6, 4))));
        assert_eq!((area(0, 0, 0, 5), area(9000, 0, 5, 5)), (None, None));
        let all = Area::new(&output, None, 1).unwrap();
        assert!(all.size == mode.size && all.has_pointer);
    }
}
