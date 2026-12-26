//! The pictures for an app that records or shares the screen. PipeWire sends them to the app.
//!
//! This file comes from niri 26.04 (`screencasting/pw_utils.rs`), with small changes. Copyright:
//! Ivan Molodetskikh and the niri contributors, GPL-3.0-or-later.

// Most of the code here works with the C structures of PipeWire.
#![allow(unsafe_op_in_unsafe_fn)]

use std::cell::RefCell;
use std::cmp::min;
use std::collections::HashMap;
use std::io::Cursor;
use std::iter::zip;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd};
use std::ptr::NonNull;
use std::rc::Rc;
use std::time::Duration;
use std::{mem, slice};

use anyhow::Context as _;
use pipewire::context::ContextRc;
use pipewire::core::{CoreRc, PW_ID_CORE};
use pipewire::main_loop::MainLoopRc;
use pipewire::properties::PropertiesBox;
use pipewire::spa::buffer::DataType;
use pipewire::spa::param::ParamType;
use pipewire::spa::param::format::{FormatProperties, MediaSubtype, MediaType};
use pipewire::spa::param::format_utils::parse_format;
use pipewire::spa::param::video::{VideoFormat, VideoInfoRaw};
use pipewire::spa::pod::deserialize::PodDeserializer;
use pipewire::spa::pod::serialize::PodSerializer;
use pipewire::spa::pod::{self, ChoiceValue, Pod, PodPropFlags, Property, PropertyFlags};
use pipewire::spa::sys::*;
use pipewire::spa::utils::{
    Choice, ChoiceEnum, ChoiceFlags, Direction, Fraction, Rectangle, SpaTypes,
};
use pipewire::spa::{self};
use pipewire::stream::{Stream, StreamFlags, StreamListener, StreamRc, StreamState};
use pipewire::sys::{pw_buffer, pw_check_library_version, pw_stream_queue_buffer};
use smithay::backend::allocator::dmabuf::{AsDmabuf, Dmabuf};
use smithay::backend::allocator::format::FormatSet;
use smithay::backend::allocator::gbm::{GbmBuffer, GbmBufferFlags, GbmDevice};
use smithay::backend::allocator::{Format, Fourcc};
use smithay::backend::drm::DrmDeviceFd;
use smithay::backend::renderer::damage::OutputDamageTracker;
use smithay::backend::renderer::element::RenderElement;
use smithay::backend::renderer::gles::{GlesMapping, GlesRenderer, GlesTexture};
use smithay::backend::renderer::sync::SyncPoint;
use smithay::backend::renderer::{Bind, Color32F, ExportMem, Offscreen};
use smithay::output::{Output, OutputModeSource};
use smithay::reexports::calloop::channel::Sender;
use smithay::reexports::calloop::generic::Generic;
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay::reexports::calloop::{Interest, LoopHandle, Mode, PostAction, RegistrationToken};
use smithay::reexports::gbm::Modifier;
use smithay::utils::{Physical, Point, Scale, Size, Transform};
use tokio::sync::mpsc::UnboundedSender;

use super::State;
use super::bus::{CursorMode, Notice};
use super::cast::Target;
use super::picture::{Picture, Pointer, draw_to_buffer};

/// The time of a frame is not exact. A frame can be this much too early.
const TOLERANCE: Duration = Duration::from_micros(100);

const CURSOR_FORMAT: spa_video_format = SPA_VIDEO_FORMAT_BGRA;
const CURSOR_BPP: u32 = 4;
const CURSOR_WIDTH: u32 = 384;
const CURSOR_HEIGHT: u32 = 384;
const CURSOR_BITMAP_SIZE: usize = (CURSOR_WIDTH * CURSOR_HEIGHT * CURSOR_BPP) as usize;
const CURSOR_META_SIZE: usize =
    mem::size_of::<spa_meta_cursor>() + mem::size_of::<spa_meta_bitmap>() + CURSOR_BITMAP_SIZE;
const BITMAP_META_OFFSET: usize = mem::size_of::<spa_meta_cursor>();
const BITMAP_DATA_OFFSET: usize = mem::size_of::<spa_meta_bitmap>();

pub struct PipeWire {
    _context: ContextRc,
    core: CoreRc,
    pub token: RegistrationToken,
    events: LoopHandle<'static, State>,
    to_state: Sender<Event>,
    to_bus: UnboundedSender<Notice>,
    gbm: GbmDevice<DrmDeviceFd>,
    formats: FormatSet,
}

/// What PipeWire tells the compositor. The numbers are the IDs of a session and of a stream.
pub enum Event {
    Stop(u64),
    Redraw(u64),
    Disconnected,
}

/// A stream of pictures.
pub struct Cast {
    events: LoopHandle<'static, State>,
    pub session: u64,
    pub id: u64,
    // The listener must go away before the stream, because it uses the stream.
    _listener: StreamListener<()>,
    pub stream: StreamRc,
    pub target: Target,
    formats: FormatSet,
    has_alpha: bool,
    cursor: CursorMode,
    last_frame: Duration,
    timer: Option<RegistrationToken>,
    /// The number of pictures. PipeWire sends it with each picture.
    count: u64,
    inner: Rc<RefCell<CastInner>>,
}

/// The part of a `Cast` that the callbacks of PipeWire also use.
#[derive(Debug)]
struct CastInner {
    is_active: bool,
    node_id: Option<u32>,
    state: CastState,
    refresh: u32,
    min_time_between_frames: Duration,
    dmabufs: HashMap<i64, Dmabuf>,
    /// The GPU still draws to these buffers. The oldest one is first. PipeWire must get them in the
    /// same order.
    rendering_buffers: Vec<(NonNull<pw_buffer>, SyncPoint)>,
}

#[allow(clippy::large_enum_variant)]
#[derive(Debug)]
enum CastState {
    ResizePending {
        pending_size: Size<u32, Physical>,
    },
    ConfirmationPending {
        size: Size<u32, Physical>,
        alpha: bool,
        modifier: Modifier,
        plane_count: i32,
    },
    Ready {
        size: Size<u32, Physical>,
        alpha: bool,
        modifier: Modifier,
        plane_count: i32,
        damage_tracker: Option<OutputDamageTracker>,
        cursor_damage_tracker: Option<OutputDamageTracker>,
        last_cursor_location: Option<Point<i32, Physical>>,
    },
}

#[derive(Debug, PartialEq, Eq)]
pub enum CastSizeChange {
    Ready,
    Pending,
}

macro_rules! make_params {
    ($params:ident, $formats:expr, $size:expr, $refresh:expr, $alpha:expr) => {
        let mut b1 = Vec::new();
        let mut b2 = Vec::new();

        let o1 = make_video_params($formats, $size, $refresh, false);
        let pod1 = make_pod(&mut b1, o1);

        let mut p1;
        let mut p2;
        $params = if $alpha {
            let o2 = make_video_params($formats, $size, $refresh, true);
            p2 = [pod1, make_pod(&mut b2, o2)];
            &mut p2[..]
        } else {
            p1 = [pod1];
            &mut p1[..]
        };
    };
}

impl PipeWire {
    pub fn new(
        events: LoopHandle<'static, State>,
        to_state: Sender<Event>,
        to_bus: UnboundedSender<Notice>,
        gbm: GbmDevice<DrmDeviceFd>,
        formats: FormatSet,
    ) -> anyhow::Result<Self> {
        for code in [Fourcc::Xrgb8888, Fourcc::Argb8888] {
            let has_format = formats.iter().any(|format| format.code == code);
            anyhow::ensure!(has_format, "the GPU cannot draw for an app");
        }
        let main_loop = MainLoopRc::new(None).context("cannot start PipeWire")?;
        let context = ContextRc::new(&main_loop, None).context("cannot start PipeWire")?;
        let core = context
            .connect_rc(None)
            .context("cannot connect to PipeWire")?;

        let sender = to_state.clone();
        let listener = core
            .add_listener_local()
            .error(move |id, _, code, message| {
                tracing::warn!("PipeWire: {message}");
                // The connection is closed.
                if id == PW_ID_CORE && code == -32 {
                    let _ = sender.send(Event::Disconnected);
                }
            })
            .register();
        // It must work until the connection closes.
        mem::forget(listener);

        struct Descriptor(MainLoopRc);
        impl AsFd for Descriptor {
            fn as_fd(&self) -> BorrowedFd<'_> {
                self.0.loop_().fd()
            }
        }
        let source = Generic::new(Descriptor(main_loop), Interest::READ, Mode::Level);
        let token = events
            .insert_source(source, |_, main_loop, _| {
                main_loop.0.loop_().iterate(Duration::ZERO);
                Ok(PostAction::Continue)
            })
            .map_err(|error| error.error)?;

        Ok(Self {
            _context: context,
            core,
            token,
            events,
            to_state,
            to_bus,
            gbm,
            formats,
        })
    }

    pub fn start_cast(
        &self,
        (session, id): (u64, u64),
        target: Target,
        size: Size<i32, Physical>,
        refresh: u32,
        mut cursor: CursorMode,
    ) -> anyhow::Result<Cast> {
        // A window can have round corners.
        let has_alpha = matches!(target, Target::Window(_));
        let (gbm, formats) = (self.gbm.clone(), self.formats.clone());
        let to_state = self.to_state.clone();
        let stop_cast = move || {
            let _ = to_state.send(Event::Stop(session));
        };
        let to_state = self.to_state.clone();
        let redraw = move || {
            let _ = to_state.send(Event::Redraw(id));
        };
        let redraw_ = redraw.clone();
        let to_bus = self.to_bus.clone();

        let stream = StreamRc::new(
            self.core.clone(),
            "tatami-screen-cast",
            PropertiesBox::new(),
        );
        let stream = stream.context("cannot create a stream")?;

        // Older versions of PipeWire have an error in this function:
        // https://gitlab.freedesktop.org/pipewire/pipewire/-/merge_requests/2538
        // SAFETY: the function only compares numbers.
        let has_cursor_data = unsafe { pw_check_library_version(1, 4, 8) };
        if cursor == CursorMode::Metadata && !has_cursor_data {
            cursor = CursorMode::Embedded;
        }

        let pending_size = Size::from((size.w as u32, size.h as u32));

        let inner = Rc::new(RefCell::new(CastInner {
            is_active: false,
            node_id: None,
            state: CastState::ResizePending { pending_size },
            refresh,
            min_time_between_frames: Duration::ZERO,
            dmabufs: HashMap::new(),
            rendering_buffers: Vec::new(),
        }));

        let listener = stream
            .add_local_listener_with_user_data(())
            .state_changed({
                let inner = inner.clone();
                let stop_cast = stop_cast.clone();
                move |stream, (), old, new| {
                    tracing::debug!("stream {id}: {old:?} -> {new:?}");
                    let mut inner = inner.borrow_mut();

                    match new {
                        StreamState::Paused => {
                            if inner.node_id.is_none() {
                                let node = stream.node_id();
                                inner.node_id = Some(node);
                                let _ = to_bus.send(Notice::Started { stream: id, node });
                            }

                            inner.is_active = false;
                        }
                        StreamState::Error(_) => {
                            if inner.is_active {
                                inner.is_active = false;
                                stop_cast();
                            }
                        }
                        StreamState::Unconnected => (),
                        StreamState::Connecting => (),
                        StreamState::Streaming => {
                            inner.is_active = true;
                            redraw();
                        }
                    }
                }
            })
            .param_changed({
                let inner = inner.clone();
                let stop_cast = stop_cast.clone();
                let gbm = gbm.clone();
                let formats = formats.clone();
                move |stream, (), param, pod| {
                    let param = ParamType::from_raw(param);
                    let mut inner = inner.borrow_mut();
                    let inner = &mut *inner;

                    if param != ParamType::Format {
                        return;
                    }

                    let Some(pod) = pod else { return };

                    let (m_type, m_subtype) = match parse_format(pod) {
                        Ok(x) => x,
                        Err(err) => {
                            tracing::warn!("cannot read the format of a stream: {err:?}");
                            return;
                        }
                    };

                    if m_type != MediaType::Video || m_subtype != MediaSubtype::Raw {
                        return;
                    }

                    let mut format = VideoInfoRaw::new();
                    if let Err(error) = format.parse(pod) {
                        tracing::warn!("cannot read the format of a stream: {error:?}");
                        return;
                    }

                    let format_size = Size::from((format.size().width, format.size().height));

                    let state = &mut inner.state;
                    if format_size != state.expected_format_size() {
                        if !matches!(&*state, CastState::ResizePending { .. }) {
                            tracing::warn!("the app asks for a wrong size");
                            stop_cast();
                            return;
                        }

                        // The answer for the last size comes later.
                        return;
                    }

                    let format_has_alpha = format.format() == VideoFormat::BGRA;
                    let fourcc = if format_has_alpha {
                        Fourcc::Argb8888
                    } else {
                        Fourcc::Xrgb8888
                    };

                    let max_frame_rate = format.max_framerate();
                    let min_frame_time = Duration::from_micros(
                        1_000_000 * u64::from(max_frame_rate.denom)
                            / u64::from(max_frame_rate.num.max(1)),
                    );
                    inner.min_time_between_frames = min_frame_time;

                    let modifier = spa::utils::Id(FormatProperties::VideoModifier.0);
                    let object = pod.as_object().ok();
                    let Some(prop_modifier) = object
                        .as_ref()
                        .and_then(|object| object.find_prop(modifier))
                    else {
                        tracing::warn!("the app does not name the layout of the buffers");
                        stop_cast();
                        return;
                    };

                    if prop_modifier.flags().contains(PodPropFlags::DONT_FIXATE) {
                        let pod_modifier = prop_modifier.value();
                        let Ok((_, modifiers)) = PodDeserializer::deserialize_from::<Choice<i64>>(
                            pod_modifier.as_bytes(),
                        ) else {
                            tracing::warn!("the layout of the buffers has a wrong type");
                            stop_cast();
                            return;
                        };

                        let ChoiceEnum::Enum { alternatives, .. } = modifiers.1 else {
                            tracing::warn!("the layout of the buffers has a wrong type");
                            stop_cast();
                            return;
                        };

                        let (modifier, plane_count) = match find_preferred_modifier(
                            &gbm,
                            format_size,
                            fourcc,
                            alternatives,
                        ) {
                            Ok(x) => x,
                            Err(err) => {
                                tracing::warn!("no layout for the buffers works: {err:?}");
                                stop_cast();
                                return;
                            }
                        };

                        *state = CastState::ConfirmationPending {
                            size: format_size,
                            alpha: format_has_alpha,
                            modifier,
                            plane_count: plane_count as i32,
                        };

                        let fixated_format = FormatSet::from_iter([Format {
                            code: fourcc,
                            modifier,
                        }]);

                        let mut b1 = Vec::new();
                        let mut b2 = Vec::new();

                        let o1 = make_video_params(
                            &fixated_format,
                            format_size,
                            inner.refresh,
                            format_has_alpha,
                        );
                        let pod1 = make_pod(&mut b1, o1);

                        let o2 = make_video_params(
                            &formats,
                            format_size,
                            inner.refresh,
                            format_has_alpha,
                        );
                        let mut params = [pod1, make_pod(&mut b2, o2)];

                        if let Err(err) = stream.update_params(&mut params) {
                            tracing::warn!("cannot change a stream: {err:?}");
                            stop_cast();
                        }

                        return;
                    }

                    // The modifier is the memory layout of the buffers.
                    let plane_count = match &*state {
                        CastState::ConfirmationPending {
                            size,
                            alpha,
                            modifier,
                            plane_count,
                        }
                        | CastState::Ready {
                            size,
                            alpha,
                            modifier,
                            plane_count,
                            ..
                        } if *alpha == format_has_alpha
                            && *modifier == Modifier::from(format.modifier()) =>
                        {
                            let size = *size;
                            let alpha = *alpha;
                            let modifier = *modifier;
                            let plane_count = *plane_count;

                            let (damage_tracker, cursor_damage_tracker) =
                                if let CastState::Ready {
                                    damage_tracker,
                                    cursor_damage_tracker,
                                    ..
                                } = &mut *state
                                {
                                    (damage_tracker.take(), cursor_damage_tracker.take())
                                } else {
                                    (None, None)
                                };

                            *state = CastState::Ready {
                                size,
                                alpha,
                                modifier,
                                plane_count,
                                damage_tracker,
                                cursor_damage_tracker,
                                last_cursor_location: None,
                            };

                            plane_count
                        }
                        _ => {
                            // The modifier is new, so test it first.
                            let (modifier, plane_count) = match find_preferred_modifier(
                                &gbm,
                                format_size,
                                fourcc,
                                vec![format.modifier() as i64],
                            ) {
                                Ok(x) => x,
                                Err(err) => {
                                    tracing::warn!("cannot create a buffer for an app: {err:?}");
                                    stop_cast();
                                    return;
                                }
                            };

                            *state = CastState::Ready {
                                size: format_size,
                                alpha: format_has_alpha,
                                modifier,
                                plane_count: plane_count as i32,
                                damage_tracker: None,
                                cursor_damage_tracker: None,
                                last_cursor_location: None,
                            };

                            plane_count as i32
                        }
                    };

                    let o1 = pod::object!(
                        SpaTypes::ObjectParamBuffers,
                        ParamType::Buffers,
                        Property::new(
                            SPA_PARAM_BUFFERS_buffers,
                            pod::Value::Choice(ChoiceValue::Int(Choice(
                                ChoiceFlags::empty(),
                                ChoiceEnum::Range {
                                    default: 8,
                                    min: 2,
                                    max: 16
                                }
                            ))),
                        ),
                        Property::new(SPA_PARAM_BUFFERS_blocks, pod::Value::Int(plane_count)),
                        Property::new(
                            SPA_PARAM_BUFFERS_dataType,
                            pod::Value::Choice(ChoiceValue::Int(Choice(
                                ChoiceFlags::empty(),
                                ChoiceEnum::Flags {
                                    default: 1 << DataType::DmaBuf.as_raw(),
                                    flags: vec![1 << DataType::DmaBuf.as_raw()],
                                },
                            ))),
                        ),
                    );

                    let o2 = pod::object!(
                        SpaTypes::ObjectParamMeta,
                        ParamType::Meta,
                        Property::new(
                            SPA_PARAM_META_type,
                            pod::Value::Id(spa::utils::Id(SPA_META_Header))
                        ),
                        Property::new(
                            SPA_PARAM_META_size,
                            pod::Value::Int(size_of::<spa_meta_header>() as i32)
                        ),
                    );
                    let mut b1 = vec![];
                    let mut b2 = vec![];
                    let mut params = vec![make_pod(&mut b1, o1), make_pod(&mut b2, o2)];

                    let mut b_cursor = vec![];
                    if cursor == CursorMode::Metadata {
                        let o_cursor = pod::object!(
                            SpaTypes::ObjectParamMeta,
                            ParamType::Meta,
                            Property::new(
                                SPA_PARAM_META_type,
                                pod::Value::Id(spa::utils::Id(SPA_META_Cursor))
                            ),
                            Property::new(
                                SPA_PARAM_META_size,
                                pod::Value::Int(CURSOR_META_SIZE as i32)
                            ),
                        );
                        params.push(make_pod(&mut b_cursor, o_cursor));
                    }

                    if let Err(err) = stream.update_params(&mut params) {
                        tracing::warn!("cannot change a stream: {err:?}");
                        stop_cast();
                    }
                }
            })
            .add_buffer({
                let inner = inner.clone();
                let stop_cast = stop_cast.clone();
                move |stream, (), buffer| {
                    let mut inner = inner.borrow_mut();

                    let (size, alpha, modifier) = if let CastState::Ready {
                        size,
                        alpha,
                        modifier,
                        ..
                    } = &inner.state
                    {
                        (*size, *alpha, *modifier)
                    } else {
                        return;
                    };

                    unsafe {
                        let spa_buffer = (*buffer).buffer;

                        let fourcc = if alpha {
                            Fourcc::Argb8888
                        } else {
                            Fourcc::Xrgb8888
                        };

                        let dmabuf = match allocate_dmabuf(&gbm, size, fourcc, modifier) {
                            Ok(dmabuf) => dmabuf,
                            Err(err) => {
                                tracing::warn!("cannot create a buffer for an app: {err:?}");
                                stop_cast();
                                return;
                            }
                        };

                        let plane_count = dmabuf.num_planes();
                        assert_eq!((*spa_buffer).n_datas as usize, plane_count);

                        for (i, (fd, (stride, offset))) in
                            zip(dmabuf.handles(), zip(dmabuf.strides(), dmabuf.offsets()))
                                .enumerate()
                        {
                            let spa_data = (*spa_buffer).datas.add(i);
                            assert!((*spa_data).type_ & (1 << DataType::DmaBuf.as_raw()) > 0);

                            (*spa_data).type_ = DataType::DmaBuf.as_raw();

                            // The apps do not use this field for GPU buffers:
                            // https://docs.pipewire.org/page_dma_buf.html
                            (*spa_data).maxsize = 1;
                            (*spa_data).fd = fd.as_raw_fd() as i64;
                            (*spa_data).flags = SPA_DATA_FLAG_READWRITE;

                            let chunk = (*spa_data).chunk;
                            (*chunk).stride = stride as i32;
                            (*chunk).offset = offset;
                        }

                        let fd = (*(*spa_buffer).datas).fd;
                        assert!(inner.dmabufs.insert(fd, dmabuf).is_none());
                    }

                    // After a change of the size, the stream can continue without a new state.
                    if inner.dmabufs.len() == 1 && stream.state() == StreamState::Streaming {
                        redraw_();
                    }
                }
            })
            .remove_buffer({
                let inner = inner.clone();
                move |_stream, (), buffer| {
                    let mut inner = inner.borrow_mut();

                    inner
                        .rendering_buffers
                        .retain(|(buf, _)| buf.as_ptr() != buffer);

                    unsafe {
                        let spa_buffer = (*buffer).buffer;
                        let spa_data = (*spa_buffer).datas;
                        assert!((*spa_buffer).n_datas > 0);

                        let fd = (*spa_data).fd;
                        inner.dmabufs.remove(&fd);
                    }
                }
            })
            .register()
            .unwrap();

        let params;
        make_params!(params, &self.formats, pending_size, refresh, has_alpha);
        stream
            .connect(
                Direction::Output,
                None,
                StreamFlags::DRIVER | StreamFlags::ALLOC_BUFFERS,
                params,
            )
            .context("cannot start the stream")?;

        Ok(Cast {
            events: self.events.clone(),
            session,
            id,
            stream,
            _listener: listener,
            target,
            formats: self.formats.clone(),
            has_alpha,
            cursor,
            last_frame: Duration::ZERO,
            timer: None,
            count: 0,
            inner,
        })
    }
}

impl Cast {
    pub fn is_active(&self) -> bool {
        self.inner.borrow().is_active
    }

    /// Whether the app is ready for pictures of this size.
    pub fn ensure_size(&self, size: Size<i32, Physical>) -> anyhow::Result<CastSizeChange> {
        let mut inner = self.inner.borrow_mut();

        let new_size = Size::from((size.w as u32, size.h as u32));

        let state = &mut inner.state;
        if matches!(state, CastState::Ready { size, .. } if *size == new_size) {
            return Ok(CastSizeChange::Ready);
        }

        if state.pending_size() == Some(new_size) {
            return Ok(CastSizeChange::Pending);
        }

        *state = CastState::ResizePending {
            pending_size: new_size,
        };

        let params;
        make_params!(
            params,
            &self.formats,
            new_size,
            inner.refresh,
            self.has_alpha
        );
        self.stream
            .update_params(params)
            .context("cannot change a stream")?;

        Ok(CastSizeChange::Pending)
    }

    pub fn set_refresh(&mut self, refresh: u32) -> anyhow::Result<()> {
        let mut inner = self.inner.borrow_mut();

        if inner.refresh == refresh {
            return Ok(());
        }

        inner.refresh = refresh;

        let size = inner.state.expected_format_size();
        let params;
        make_params!(params, &self.formats, size, refresh, self.has_alpha);
        self.stream
            .update_params(params)
            .context("cannot change a stream")?;

        Ok(())
    }

    /// Whether the app gets no picture at this time, because the last one is too new. The screen is
    /// then drawn again later.
    pub fn must_wait(&mut self, output: &Output, time: Duration) -> bool {
        let interval = self.inner.borrow().min_time_between_frames;
        let delay = wait_time(self.last_frame, time, interval);
        if delay.is_zero() {
            if let Some(timer) = self.timer.take() {
                self.events.remove(timer);
            }
            return false;
        }
        if self.timer.is_none() {
            let (id, output) = (self.id, output.clone());
            let timer = Timer::from_duration(delay);
            let timer = self.events.insert_source(timer, move |_, _, state| {
                state.backend.request_redraw(Some(&output));
                if let Some(cast) = state.casts.find(id) {
                    cast.timer = None;
                }
                TimeoutAction::Drop
            });
            self.timer = timer.ok();
        }
        true
    }

    pub fn stop(mut self) {
        if let Some(timer) = self.timer.take() {
            self.events.remove(timer);
        }
        if let Err(error) = self.stream.disconnect() {
            tracing::warn!("cannot stop a stream: {error}");
        }
    }

    fn dequeue_available_buffer(&mut self) -> Option<NonNull<pw_buffer>> {
        unsafe { NonNull::new(self.stream.dequeue_raw_buffer()) }
    }

    fn queue_completed_buffers(&mut self) {
        let mut inner = self.inner.borrow_mut();

        // A buffer that is ready must wait for the older ones, so that the order stays correct.
        let first_in_progress_idx = inner
            .rendering_buffers
            .iter()
            .position(|(_, sync)| !sync.is_reached())
            .unwrap_or(inner.rendering_buffers.len());

        for (buffer, _) in inner.rendering_buffers.drain(..first_in_progress_idx) {
            unsafe {
                pw_stream_queue_buffer(self.stream.as_raw_ptr(), buffer.as_ptr());
            }
        }
    }

    unsafe fn queue_after_sync(&mut self, pw_buffer: NonNull<pw_buffer>, sync_point: SyncPoint) {
        let mut inner = self.inner.borrow_mut();

        let mut sync_point = sync_point;
        let sync_fd = match sync_point.export() {
            Some(sync_fd) => Some(sync_fd),
            None => {
                // The buffer is ready, or the driver cannot tell when it is ready. Without this
                // line, the stream would stop in the second case.
                sync_point = SyncPoint::signaled();
                None
            }
        };

        inner.rendering_buffers.push((pw_buffer, sync_point));
        drop(inner);

        match sync_fd {
            None => {
                self.queue_completed_buffers();
            }
            Some(sync_fd) => {
                let id = self.id;
                let source = Generic::new(sync_fd, Interest::READ, Mode::OneShot);
                let result = self.events.insert_source(source, move |_, _, state| {
                    if let Some(cast) = state.casts.find(id) {
                        cast.queue_completed_buffers();
                    }
                    Ok(PostAction::Remove)
                });
                if let Err(error) = result {
                    tracing::warn!("cannot wait for the GPU: {error}");
                }
            }
        }
    }

    /// Sends a picture if something changed. `time` is the time when the screen shows it.
    pub fn draw(&mut self, renderer: &mut GlesRenderer, picture: &Picture, time: Duration) {
        if self.dequeue_buffer_and_render(renderer, picture) {
            self.last_frame = time;
        }
    }

    fn dequeue_buffer_and_render(
        &mut self,
        renderer: &mut GlesRenderer,
        picture: &Picture,
    ) -> bool {
        let (size, scale) = (picture.size, Scale::from(picture.scale));
        let mut inner = self.inner.borrow_mut();

        let CastState::Ready {
            damage_tracker,
            cursor_damage_tracker,
            last_cursor_location,
            ..
        } = &mut inner.state
        else {
            return false;
        };
        let damage_tracker = damage_tracker
            .get_or_insert_with(|| OutputDamageTracker::new(size, scale, Transform::Normal));
        let cursor_damage_tracker = cursor_damage_tracker.get_or_insert_with(|| {
            OutputDamageTracker::new(
                Size::from((CURSOR_WIDTH as _, CURSOR_HEIGHT as _)),
                scale,
                Transform::Normal,
            )
        });

        // A new size also starts a new tracker, but a new scale does not.
        let OutputModeSource::Static { scale: t_scale, .. } = damage_tracker.mode() else {
            unreachable!();
        };
        if *t_scale != scale {
            *damage_tracker = OutputDamageTracker::new(size, scale, Transform::Normal);
            *cursor_damage_tracker = OutputDamageTracker::new(
                Size::from((CURSOR_WIDTH as _, CURSOR_HEIGHT as _)),
                scale,
                Transform::Normal,
            );
        }

        let mut has_cursor_update = false;
        let mut redraw_cursor = false;

        let parts = match self.cursor {
            CursorMode::Embedded => &picture.parts[..],
            // The app draws the pointer, or there is none.
            CursorMode::Hidden | CursorMode::Metadata => &picture.parts[picture.pointer_parts..],
        };
        let Ok((damage, states)) = damage_tracker.damage_output(1, parts) else {
            return false;
        };

        let pointer = (self.cursor == CursorMode::Metadata).then(|| picture.pointer());
        if let Some(pointer) = &pointer {
            let damage = cursor_damage_tracker.damage_output(1, &pointer.parts);
            redraw_cursor = damage.is_ok_and(|(damage, _)| damage.is_some());
            has_cursor_update = redraw_cursor || *last_cursor_location != Some(pointer.location);
        }

        if damage.is_none() && !has_cursor_update {
            return false;
        }
        *last_cursor_location = pointer.as_ref().map(|pointer| pointer.location);
        drop(inner);

        let Some(pw_buffer) = self.dequeue_available_buffer() else {
            tracing::debug!("the app is too slow for a picture");
            return false;
        };
        let buffer = pw_buffer.as_ptr();

        let mut inner = self.inner.borrow_mut();
        let inner_ = &mut *inner;
        let CastState::Ready { damage_tracker, .. } = &mut inner_.state else {
            unreachable!()
        };
        let damage_tracker = damage_tracker.as_mut().unwrap();

        unsafe {
            let spa_buffer = (*buffer).buffer;

            if let Some(pointer) = &pointer {
                add_cursor_metadata(renderer, spa_buffer, pointer, scale, redraw_cursor);
            }

            let fd = (*(*spa_buffer).datas).fd;
            let dmabuf = inner_.dmabufs[&fd].clone();

            let background = picture.background;
            let res = draw_to_buffer(renderer, damage_tracker, &dmabuf, parts, background, states);
            drop(inner);

            match res {
                Ok(sync_point) => {
                    mark_buffer_as_good(pw_buffer, &mut self.count);
                    self.queue_after_sync(pw_buffer, sync_point);
                    true
                }
                Err(err) => {
                    tracing::warn!("cannot draw for an app: {err:?}");
                    return_unused_buffer(&self.stream, pw_buffer);
                    false
                }
            }
        }
    }
}

impl CastState {
    fn pending_size(&self) -> Option<Size<u32, Physical>> {
        match self {
            CastState::ResizePending { pending_size } => Some(*pending_size),
            CastState::ConfirmationPending { size, .. } => Some(*size),
            CastState::Ready { .. } => None,
        }
    }

    fn expected_format_size(&self) -> Size<u32, Physical> {
        match self {
            CastState::ResizePending { pending_size } => *pending_size,
            CastState::ConfirmationPending { size, .. } => *size,
            CastState::Ready { size, .. } => *size,
        }
    }
}

/// The time until the next picture. `time` is the time of the screen.
fn wait_time(last: Duration, time: Duration, interval: Duration) -> Duration {
    // The times of the screen can go back, for example after a change of the refresh rate.
    if last.is_zero() || time < last {
        return Duration::ZERO;
    }
    let delay = interval.saturating_sub(time - last);
    if delay < TOLERANCE {
        Duration::ZERO
    } else {
        delay
    }
}

fn make_video_params(
    formats: &FormatSet,
    size: Size<u32, Physical>,
    refresh: u32,
    alpha: bool,
) -> pod::Object {
    let format = if alpha {
        VideoFormat::BGRA
    } else {
        VideoFormat::BGRx
    };

    let fourcc = if alpha {
        Fourcc::Argb8888
    } else {
        Fourcc::Xrgb8888
    };

    let formats: Vec<_> = formats
        .iter()
        .filter_map(|f| (f.code == fourcc).then_some(u64::from(f.modifier) as i64))
        .collect();

    let dont_fixate = if formats.len() > 1 {
        PropertyFlags::DONT_FIXATE
    } else {
        PropertyFlags::empty()
    };

    pod::object!(
        SpaTypes::ObjectParamFormat,
        ParamType::EnumFormat,
        pod::property!(FormatProperties::MediaType, Id, MediaType::Video),
        pod::property!(FormatProperties::MediaSubtype, Id, MediaSubtype::Raw),
        pod::property!(FormatProperties::VideoFormat, Id, format),
        Property {
            key: FormatProperties::VideoModifier.as_raw(),
            flags: PropertyFlags::MANDATORY | dont_fixate,
            value: pod::Value::Choice(ChoiceValue::Long(Choice(
                ChoiceFlags::empty(),
                ChoiceEnum::Enum {
                    default: formats[0],
                    alternatives: formats,
                }
            )))
        },
        pod::property!(
            FormatProperties::VideoSize,
            Rectangle,
            Rectangle {
                width: size.w,
                height: size.h,
            }
        ),
        pod::property!(
            FormatProperties::VideoFramerate,
            Fraction,
            Fraction { num: 0, denom: 1 }
        ),
        pod::property!(
            FormatProperties::VideoMaxFramerate,
            Choice,
            Range,
            Fraction,
            Fraction {
                num: refresh,
                denom: 1000
            },
            Fraction { num: 1, denom: 1 },
            Fraction {
                num: refresh,
                denom: 1000
            }
        ),
    )
}

fn make_pod(buffer: &mut Vec<u8>, object: pod::Object) -> &Pod {
    PodSerializer::serialize(Cursor::new(&mut *buffer), &pod::Value::Object(object)).unwrap();
    Pod::from_bytes(buffer).unwrap()
}

fn find_preferred_modifier(
    gbm: &GbmDevice<DrmDeviceFd>,
    size: Size<u32, Physical>,
    fourcc: Fourcc,
    modifiers: Vec<i64>,
) -> anyhow::Result<(Modifier, usize)> {
    let (buffer, modifier) = allocate_buffer(gbm, size, fourcc, &modifiers)?;

    let dmabuf = buffer.export().context("cannot share the buffer")?;
    let plane_count = dmabuf.num_planes();

    Ok((modifier, plane_count))
}

fn allocate_buffer(
    gbm: &GbmDevice<DrmDeviceFd>,
    size: Size<u32, Physical>,
    fourcc: Fourcc,
    modifiers: &[i64],
) -> anyhow::Result<(GbmBuffer, Modifier)> {
    let (w, h) = (size.w, size.h);
    let flags = GbmBufferFlags::RENDERING;

    if modifiers.len() == 1 && Modifier::from(modifiers[0] as u64) == Modifier::Invalid {
        let bo = gbm
            .create_buffer_object::<()>(w, h, fourcc, flags)
            .context("cannot create the buffer")?;

        let buffer = GbmBuffer::from_bo(bo, true);
        Ok((buffer, Modifier::Invalid))
    } else {
        let modifiers = modifiers
            .iter()
            .map(|m| Modifier::from(*m as u64))
            .filter(|m| *m != Modifier::Invalid);

        let bo = gbm
            .create_buffer_object_with_modifiers2::<()>(w, h, fourcc, modifiers, flags)
            .context("cannot create the buffer")?;

        let modifier = bo.modifier();
        let buffer = GbmBuffer::from_bo(bo, false);
        Ok((buffer, modifier))
    }
}

fn allocate_dmabuf(
    gbm: &GbmDevice<DrmDeviceFd>,
    size: Size<u32, Physical>,
    fourcc: Fourcc,
    modifier: Modifier,
) -> anyhow::Result<Dmabuf> {
    let (buffer, _modifier) = allocate_buffer(gbm, size, fourcc, &[u64::from(modifier) as i64])?;
    let dmabuf = buffer.export().context("cannot share the buffer")?;
    Ok(dmabuf)
}

unsafe fn return_unused_buffer(stream: &Stream, pw_buffer: NonNull<pw_buffer>) {
    // Only new versions of PipeWire can take a buffer back, so tell the app to ignore it.
    let pw_buffer = pw_buffer.as_ptr();
    let spa_buffer = (*pw_buffer).buffer;
    let chunk = (*(*spa_buffer).datas).chunk;
    // Some apps look at the size, and not at the flag.
    (*chunk).size = 0;
    (*chunk).flags = SPA_CHUNK_FLAG_CORRUPTED as i32;

    if let Some(header) = find_meta_header(spa_buffer) {
        let header = header.as_ptr();
        (*header).flags = SPA_META_HEADER_FLAG_CORRUPTED;
    }

    pw_stream_queue_buffer(stream.as_raw_ptr(), pw_buffer);
}

unsafe fn mark_buffer_as_good(pw_buffer: NonNull<pw_buffer>, sequence: &mut u64) {
    let pw_buffer = pw_buffer.as_ptr();
    let spa_buffer = (*pw_buffer).buffer;
    let chunk = (*(*spa_buffer).datas).chunk;

    // The apps do not need this field for GPU buffers. But OBS ignores a buffer with the size 0:
    // https://docs.pipewire.org/page_dma_buf.html
    (*chunk).size = 1;
    (*chunk).flags = SPA_CHUNK_FLAG_NONE as i32;

    *sequence = sequence.wrapping_add(1);
    if let Some(header) = find_meta_header(spa_buffer) {
        let header = header.as_ptr();
        (*header).flags = 0;
        (*header).seq = *sequence;
    }
}

unsafe fn find_meta_header(buffer: *mut spa_buffer) -> Option<NonNull<spa_meta_header>> {
    let p = spa_buffer_find_meta_data(buffer, SPA_META_Header, size_of::<spa_meta_header>()).cast();
    NonNull::new(p)
}

unsafe fn add_cursor_metadata(
    renderer: &mut GlesRenderer,
    spa_buffer: *mut spa_buffer,
    pointer: &Pointer<'_>,
    scale: Scale<f64>,
    redraw: bool,
) {
    unsafe {
        let cursor_meta_ptr: *mut spa_meta_cursor = spa_buffer_find_meta_data(
            spa_buffer,
            SPA_META_Cursor,
            mem::size_of::<spa_meta_cursor>(),
        )
        .cast();
        let Some(cursor_meta) = cursor_meta_ptr.as_mut() else {
            return;
        };

        cursor_meta.id = 1;
        cursor_meta.position.x = pointer.location.x;
        cursor_meta.position.y = pointer.location.y;
        cursor_meta.hotspot.x = pointer.hotspot.x;
        cursor_meta.hotspot.y = pointer.hotspot.y;

        if !redraw {
            cursor_meta.bitmap_offset = 0;
            return;
        }

        cursor_meta.bitmap_offset = BITMAP_META_OFFSET as _;

        let bitmap_meta_ptr = cursor_meta_ptr
            .byte_add(BITMAP_META_OFFSET)
            .cast::<spa_meta_bitmap>();
        let bitmap_meta = &mut *bitmap_meta_ptr;

        // An empty image is not possible, because the apps then keep the last one. So the pointer is
        // one transparent pixel if it is not visible.
        bitmap_meta.offset = BITMAP_DATA_OFFSET as _;
        bitmap_meta.size.width = 1;
        bitmap_meta.size.height = 1;
        bitmap_meta.stride = CURSOR_BPP as i32;
        bitmap_meta.format = CURSOR_FORMAT;

        let bitmap_data = bitmap_meta_ptr.cast::<u8>().add(BITMAP_DATA_OFFSET);
        let bitmap_slice = slice::from_raw_parts_mut(bitmap_data, CURSOR_BITMAP_SIZE);
        bitmap_slice[..4].copy_from_slice(&[0, 0, 0, 0]);

        let size = Size::new(
            min(pointer.size.w, CURSOR_WIDTH as i32),
            min(pointer.size.h, CURSOR_HEIGHT as i32),
        );
        if size.w == 0 || size.h == 0 {
            return;
        }

        let mapping = match draw_to_memory(renderer, size, scale, &pointer.parts) {
            Ok(mapping) => mapping,
            Err(error) => {
                tracing::warn!("cannot draw the pointer for an app: {error:#}");
                return;
            }
        };
        let Ok(pixels) = renderer.map_texture(&mapping) else {
            return;
        };
        bitmap_slice[..pixels.len()].copy_from_slice(pixels);

        bitmap_meta.size.width = size.w as _;
        bitmap_meta.size.height = size.h as _;
        bitmap_meta.stride = size.w * CURSOR_BPP as i32;
    }
}

/// Draws the pointer to a picture in the memory.
fn draw_to_memory(
    renderer: &mut GlesRenderer,
    size: Size<i32, Physical>,
    scale: Scale<f64>,
    parts: &[impl RenderElement<GlesRenderer>],
) -> anyhow::Result<GlesMapping> {
    let area = size.to_logical(1).to_buffer(1, Transform::Normal);
    let mut texture: GlesTexture = renderer.create_buffer(Fourcc::Argb8888, area)?;
    let mut target = renderer.bind(&mut texture)?;
    OutputDamageTracker::new(size, scale, Transform::Normal)
        .render_output(renderer, &mut target, 0, parts, Color32F::TRANSPARENT)
        .map_err(|error| anyhow::anyhow!("{error}"))?;
    let area = smithay::utils::Rectangle::from_size(area);
    Ok(renderer.copy_framebuffer(&target, area, Fourcc::Argb8888)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_app_gets_no_picture_too_early() {
        let us = Duration::from_micros;
        let second_frame = |time: u64| wait_time(us(1_000_000), us(1_000_000 + time), us(16_666));
        assert_eq!(second_frame(16_666), Duration::ZERO);
        assert_eq!(second_frame(16_600), Duration::ZERO);
        assert_eq!(second_frame(8_333), us(8_333));
        assert_eq!(second_frame(50_000), Duration::ZERO);
        assert_eq!(wait_time(Duration::ZERO, us(5), us(16_666)), Duration::ZERO);
        assert_eq!(wait_time(us(9), us(5), us(16_666)), Duration::ZERO);
    }
}
