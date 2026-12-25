//! The sound devices and the volume of each app, through the PulseAudio protocol of PipeWire.

use std::ffi::{CStr, CString};
use std::io::Cursor;

use anyhow::{Context as _, Result, bail};
use pulseaudio::protocol::{
    self, AuthParams, AuthReply, ChannelVolume, Command, CommandReply, Prop, Props, ServerInfo,
    SetClientNameReply, SetDeviceMuteParams, SetDeviceVolumeParams, SetStreamMuteParams,
    SetStreamVolumeParams, SinkInfo, SinkInputInfo, SourceInfo, SubscriptionMask, Volume,
};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;

use super::{CONFIRM, State};

/// 100 %.
const NORMAL_VOLUME: u32 = 0x10000;
/// The crate does not export the types of these two values.
const PORT_NOT_AVAILABLE: u32 = 1;
const PORT_HDMI: u32 = 10;
/// Larger messages are an error.
const MAX_MESSAGE: usize = 16 * 1024 * 1024;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Audio {
    pub outputs: Vec<Device>,
    pub inputs: Vec<Device>,
    pub streams: Vec<Stream>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Device {
    /// The name in the sound server.
    pub id: String,
    pub name: String,
    pub level: Level,
    pub default: bool,
    /// Whether the device is a display.
    pub display: bool,
}

/// The sound of an app.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stream {
    pub id: u32,
    pub app: String,
    pub title: String,
    pub level: Level,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Level {
    pub percent: u8,
    pub muted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Target {
    Output(String),
    Input(String),
    Stream(u32),
}

impl Audio {
    pub fn output(&self) -> Option<&Device> {
        self.outputs.iter().find(|device| device.default)
    }

    pub fn input(&self) -> Option<&Device> {
        self.inputs.iter().find(|device| device.default)
    }

    /// The sound device of a projector or a different display.
    pub fn display(&self) -> Option<&Device> {
        self.outputs.iter().find(|device| device.display)
    }
}

/// A connection to the sound server.
struct Client {
    stream: UnixStream,
    sequence: u32,
    version: u16,
    /// Whether an event came while the client waited for a reply.
    has_event: bool,
}

impl Client {
    async fn connect() -> Result<Self> {
        let path = pulseaudio::socket_path_from_env().context("there is no sound server")?;
        let mut client = Self {
            stream: UnixStream::connect(path).await?,
            sequence: 0,
            version: protocol::MAX_VERSION,
            has_event: false,
        };
        let cookie = pulseaudio::cookie_path_from_env()
            .and_then(|path| std::fs::read(path).ok())
            .unwrap_or_default();
        let auth = AuthParams {
            version: protocol::MAX_VERSION,
            supports_shm: false,
            supports_memfd: false,
            cookie,
        };
        let reply: AuthReply = client.request(&Command::Auth(auth)).await?;
        client.version = client.version.min(reply.version);
        let mut props = Props::new();
        props.set(Prop::ApplicationName, c"Tatami");
        let _: SetClientNameReply = client.request(&Command::SetClientName(props)).await?;
        Ok(client)
    }

    async fn request<T: CommandReply>(&mut self, command: &Command) -> Result<T> {
        let message = self.exchange(command).await?;
        let (_, reply) = protocol::read_reply_message(&mut Cursor::new(message), self.version)?;
        Ok(reply)
    }

    /// Sends a command that has an empty reply.
    async fn run(&mut self, command: &Command) -> Result<()> {
        let message = self.exchange(command).await?;
        protocol::read_ack_message(&mut Cursor::new(message))?;
        Ok(())
    }

    async fn exchange(&mut self, command: &Command) -> Result<Vec<u8>> {
        self.sequence += 1;
        let mut message = Vec::new();
        protocol::write_command_message(&mut message, self.sequence, command, self.version)?;
        self.stream.write_all(&message).await?;
        loop {
            let message = self.read().await?;
            if sequence(&message) == Some(self.sequence) {
                return Ok(message);
            }
            self.has_event = true;
        }
    }

    /// Reads one message, with its header.
    async fn read(&mut self) -> Result<Vec<u8>> {
        let mut message = vec![0; protocol::DESCRIPTOR_SIZE];
        self.stream.read_exact(&mut message).await?;
        let length = protocol::read_descriptor(&mut Cursor::new(&message))?.length as usize;
        if length > MAX_MESSAGE {
            bail!("the sound server sent a message that is too long");
        }
        message.resize(protocol::DESCRIPTOR_SIZE + length, 0);
        self.stream
            .read_exact(&mut message[protocol::DESCRIPTOR_SIZE..])
            .await?;
        Ok(message)
    }

    async fn audio(&mut self) -> Result<Audio> {
        let server: ServerInfo = self.request(&Command::GetServerInfo).await?;
        let sinks: Vec<SinkInfo> = self.request(&Command::GetSinkInfoList).await?;
        let sources: Vec<SourceInfo> = self.request(&Command::GetSourceInfoList).await?;
        let streams: Vec<SinkInputInfo> = self.request(&Command::GetSinkInputInfoList).await?;
        Ok(Audio {
            outputs: sinks
                .into_iter()
                .filter_map(|sink| output(sink, server.default_sink_name.as_deref()))
                .collect(),
            inputs: sources
                .into_iter()
                // Each output also has a source with its sound.
                .filter(|source| !source.name.to_bytes().ends_with(b".monitor"))
                .map(|source| Device {
                    default: Some(&source.name) == server.default_source_name.as_ref(),
                    name: text(source.description.as_deref().unwrap_or(&source.name)),
                    id: text(&source.name),
                    level: level(&source.cvolume, source.muted),
                    display: false,
                })
                .collect(),
            streams: streams
                .into_iter()
                .filter(|stream| stream.has_volume)
                .map(|stream| {
                    let title = text(&stream.name);
                    let app = stream.props.get(Prop::ApplicationName);
                    Stream {
                        id: stream.index,
                        app: app
                            .and_then(|app| CStr::from_bytes_until_nul(app).ok())
                            .map_or_else(|| title.clone(), text),
                        title,
                        level: level(&stream.cvolume, stream.muted),
                    }
                })
                .collect(),
        })
    }
}

/// `None` if nothing is connected to the output.
fn output(sink: SinkInfo, default: Option<&CStr>) -> Option<Device> {
    let port = sink.ports.get(sink.active_port);
    if port.is_some_and(|port| port.available as u32 == PORT_NOT_AVAILABLE) {
        return None;
    }
    let is_display = port.is_some_and(|port| port.port_type as u32 == PORT_HDMI)
        || text(&sink.name).to_lowercase().contains("hdmi");
    Some(Device {
        default: Some(&*sink.name) == default,
        name: text(sink.description.as_deref().unwrap_or(&sink.name)),
        id: text(&sink.name),
        level: level(&sink.cvolume, sink.muted),
        display: is_display,
    })
}

/// The sequence number of a reply. `None` for an event.
fn sequence(message: &[u8]) -> Option<u32> {
    // Each number has one byte for its type and four bytes for its value.
    let number = |start: usize| {
        let bytes = message.get(start + 1..start + 5)?;
        Some(u32::from_be_bytes(bytes.try_into().ok()?))
    };
    // The events have the number `u32::MAX`.
    number(protocol::DESCRIPTOR_SIZE + 5).filter(|sequence| *sequence != u32::MAX)
}

fn text(text: &CStr) -> String {
    text.to_string_lossy().into_owned()
}

fn level(volume: &ChannelVolume, muted: bool) -> Level {
    let volume = loudest(volume);
    let percent =
        (u64::from(volume) * 100 + u64::from(NORMAL_VOLUME) / 2) / u64::from(NORMAL_VOLUME);
    Level {
        percent: percent.min(u8::MAX.into()) as u8,
        muted,
    }
}

fn loudest(volume: &ChannelVolume) -> u32 {
    let channels = volume.channels().iter();
    channels.map(Volume::as_u32).max().unwrap_or_default()
}

/// Changes the volume, but keeps the balance between left and right.
fn scale(old: &ChannelVolume, percent: u8) -> ChannelVolume {
    let new = u64::from(percent) * u64::from(NORMAL_VOLUME) / 100;
    let loudest = u64::from(loudest(old));
    let mut volume = ChannelVolume::empty();
    for channel in old.channels() {
        let value = match loudest {
            0 => new,
            loudest => u64::from(channel.as_u32()) * new / loudest,
        };
        volume.push(Volume::from_u32_clamped(value as u32));
    }
    volume
}

pub async fn watch(state: State) -> Result<()> {
    let mut client = Client::connect().await?;
    let events = SubscriptionMask::SINK
        | SubscriptionMask::SOURCE
        | SubscriptionMask::SINK_INPUT
        | SubscriptionMask::SERVER;
    client.run(&Command::Subscribe(events)).await?;
    loop {
        client.has_event = false;
        let audio = client.audio().await?;
        state.update(|system| system.audio = Some(audio));
        if !client.has_event {
            client.read().await?;
        }
    }
}

pub async fn set_default(state: &State, id: String, input: bool) -> Result<()> {
    let mut client = Client::connect().await?;
    let name = CString::new(&*id)?;
    let command = if input {
        Command::SetDefaultSource(name)
    } else {
        Command::SetDefaultSink(name)
    };
    client.run(&command).await?;
    let is_done = state
        .wait(CONFIRM, |system| {
            let Some(audio) = &system.audio else {
                return false;
            };
            let device = if input { audio.input() } else { audio.output() };
            device.is_some_and(|device| device.id == id)
        })
        .await;
    if !is_done {
        bail!("The sound server did not change the device");
    }
    Ok(())
}

pub async fn set_volume(target: &Target, percent: u8) -> Result<()> {
    let percent = percent.min(100);
    let mut client = Client::connect().await?;
    let command = match target {
        Target::Output(id) => {
            let sinks: Vec<SinkInfo> = client.request(&Command::GetSinkInfoList).await?;
            let sink = sinks.into_iter().find(|sink| text(&sink.name) == *id);
            let sink = sink.context("The device does not exist")?;
            Command::SetSinkVolume(device_volume(sink.index, &sink.cvolume, percent))
        }
        Target::Input(id) => {
            let sources: Vec<SourceInfo> = client.request(&Command::GetSourceInfoList).await?;
            let source = sources.into_iter().find(|source| text(&source.name) == *id);
            let source = source.context("The device does not exist")?;
            Command::SetSourceVolume(device_volume(source.index, &source.cvolume, percent))
        }
        Target::Stream(id) => {
            let stream: SinkInputInfo = client.request(&Command::GetSinkInputInfo(*id)).await?;
            Command::SetSinkInputVolume(SetStreamVolumeParams {
                index: *id,
                volume: scale(&stream.cvolume, percent),
            })
        }
    };
    client.run(&command).await
}

fn device_volume(index: u32, old: &ChannelVolume, percent: u8) -> SetDeviceVolumeParams {
    SetDeviceVolumeParams {
        device_index: Some(index),
        device_name: None,
        volume: scale(old, percent),
    }
}

pub async fn set_mute(target: &Target, mute: bool) -> Result<()> {
    let device = |id: &str| -> Result<SetDeviceMuteParams> {
        Ok(SetDeviceMuteParams {
            device_index: None,
            device_name: Some(CString::new(id)?),
            mute,
        })
    };
    let command = match target {
        Target::Output(id) => Command::SetSinkMute(device(id)?),
        Target::Input(id) => Command::SetSourceMute(device(id)?),
        Target::Stream(index) => Command::SetSinkInputMute(SetStreamMuteParams {
            index: *index,
            mute,
        }),
    };
    Client::connect().await?.run(&command).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn volume(channels: &[u32]) -> ChannelVolume {
        let mut volume = ChannelVolume::empty();
        for channel in channels {
            volume.push(Volume::from_u32_clamped(*channel));
        }
        volume
    }

    #[test]
    fn a_new_volume_keeps_the_balance() {
        let new = scale(&volume(&[0x8000, 0x4000]), 100);
        assert_eq!(new, volume(&[0x10000, 0x8000]));
        assert_eq!(scale(&volume(&[0, 0]), 50), volume(&[0x8000, 0x8000]));
    }

    #[test]
    fn each_percent_is_the_same_after_a_change() {
        for percent in 0..=100 {
            let new = scale(&volume(&[0x10000]), percent);
            assert_eq!(level(&new, false).percent, percent);
        }
    }

    #[test]
    fn an_event_is_not_a_reply() {
        let mut message = Vec::new();
        protocol::write_command_message(&mut message, 7, &Command::GetServerInfo, 35).unwrap();
        assert_eq!(sequence(&message), Some(7));
        protocol::write_command_message(&mut message, 7, &Command::GetServerInfo, 35).unwrap();
        message[26..30].fill(0xff);
        assert_eq!(sequence(&message), None);
        assert_eq!(sequence(&message[..10]), None);
    }
}
