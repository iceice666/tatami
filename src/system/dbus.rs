//! Short functions for the D-Bus services.

use std::collections::HashMap;
use std::time::Duration;

use anyhow::{Result, anyhow, bail};
use futures_util::stream::{self, Stream, StreamExt};
use zbus::fdo::{DBusProxy, RequestNameFlags, RequestNameReply};
use zbus::message::Type;
use zbus::names::BusName;
use zbus::zvariant::{DynamicType, OwnedObjectPath, OwnedValue, Type as Signature, Value};
use zbus::{Connection, MatchRule, Message, MessageStream};

pub type Values = HashMap<String, OwnedValue>;

/// Calls a method that has no result or whose result is not necessary.
pub async fn run<B>(
    connection: &Connection,
    (service, path, interface): (&str, &str, &str),
    method: &str,
    body: &B,
) -> Result<()>
where
    B: serde::Serialize + DynamicType,
{
    connection
        .call_method(Some(service), path, Some(interface), method, body)
        .await
        .map(drop)
        .map_err(readable)
}

pub async fn call<B, R>(
    connection: &Connection,
    (service, path, interface): (&str, &str, &str),
    method: &str,
    body: &B,
) -> Result<R>
where
    B: serde::Serialize + DynamicType,
    R: serde::de::DeserializeOwned + Signature,
{
    let reply = connection
        .call_method(Some(service), path, Some(interface), method, body)
        .await
        .map_err(readable)?;
    Ok(reply.body().deserialize()?)
}

/// The message of the service, without the name of the D-Bus error if there is a message.
fn readable(error: zbus::Error) -> anyhow::Error {
    match error {
        zbus::Error::MethodError(name, None, _) => anyhow!("{name}"),
        zbus::Error::MethodError(_, Some(message), _) => anyhow!(message),
        error => error.into(),
    }
}

pub async fn properties(
    connection: &Connection,
    (service, path, interface): (&str, &str, &str),
) -> Result<Values> {
    let target = (service, path, "org.freedesktop.DBus.Properties");
    call(connection, target, "GetAll", &interface).await
}

pub async fn set(
    connection: &Connection,
    (service, path, interface): (&str, &str, &str),
    property: &str,
    value: impl Into<Value<'_>>,
) -> Result<()> {
    let target = (service, path, "org.freedesktop.DBus.Properties");
    run(
        connection,
        target,
        "Set",
        &(interface, property, value.into()),
    )
    .await
}

/// Waits until this program gets the name. Another program can have it now.
pub async fn wait_for_name(connection: &Connection, name: &str) -> Result<()> {
    let bus = DBusProxy::new(connection).await?;
    let mut acquired = bus.receive_name_acquired().await?;
    // The default flags of zbus do not wait. Two different flags have no common bit, so the result
    // has no flags.
    let no_flags = RequestNameFlags::DoNotQueue & RequestNameFlags::ReplaceExisting;
    let reply = connection.request_name_with_flags(name, no_flags).await?;
    if !matches!(reply, RequestNameReply::InQueue) {
        return Ok(());
    }
    tracing::info!("another program has the D-Bus name {name}");
    while let Some(signal) = acquired.next().await {
        if signal.args()?.name() == name {
            return Ok(());
        }
    }
    bail!("the D-Bus connection closed")
}

/// `None` if the property does not exist or has a different type.
pub fn get<T: TryFrom<OwnedValue>>(values: &Values, property: &str) -> Option<T> {
    T::try_from(values.get(property)?.try_clone().ok()?).ok()
}

/// All objects of a service that has an `ObjectManager`.
pub struct Objects(HashMap<OwnedObjectPath, HashMap<String, Values>>);

impl Objects {
    pub async fn read(connection: &Connection, service: &str, path: &str) -> Result<Self> {
        let target = (service, path, "org.freedesktop.DBus.ObjectManager");
        Ok(Self(
            call(connection, target, "GetManagedObjects", &()).await?,
        ))
    }

    pub fn get<T: TryFrom<OwnedValue>>(
        &self,
        path: &str,
        interface: &str,
        property: &str,
    ) -> Option<T> {
        let object = self
            .0
            .iter()
            .find(|(object, _)| object.as_str() == path)
            .map(|(_, interfaces)| interfaces)?;
        get(object.get(interface)?, property)
    }

    pub fn with(&self, interface: &str) -> impl Iterator<Item = (&str, &Values)> {
        self.0
            .iter()
            .filter_map(move |(path, interfaces)| Some((path.as_str(), interfaces.get(interface)?)))
    }
}

/// All signals of a service. Use a connection for only one service, because zbus cannot check the
/// sender.
pub async fn signals(
    connection: &Connection,
    service: &'static str,
) -> Result<impl Stream<Item = zbus::Result<Message>> + Unpin + use<>> {
    let all = MatchRule::builder()
        .msg_type(Type::Signal)
        .sender(BusName::try_from(service)?)?
        .build();
    // The bus sends this signal when the service stops.
    let owner = MatchRule::builder()
        .msg_type(Type::Signal)
        .sender("org.freedesktop.DBus")?
        .member("NameOwnerChanged")?
        .arg(0, service)?
        .build();
    Ok(stream::select(
        MessageStream::for_match_rule(all, connection, None).await?,
        MessageStream::for_match_rule(owner, connection, None).await?,
    ))
}

/// Waits for a signal, and for the other signals that come at almost the same time.
pub async fn changed(
    signals: &mut (impl Stream<Item = zbus::Result<Message>> + Unpin),
    mut inspect: impl FnMut(&Message),
) -> Result<()> {
    let Some(message) = signals.next().await else {
        bail!("the D-Bus connection closed");
    };
    inspect(&message?);
    let more = async {
        while let Some(Ok(message)) = signals.next().await {
            inspect(&message);
        }
    };
    let _ = tokio::time::timeout(Duration::from_millis(50), more).await;
    Ok(())
}
