//! Asks the user for the password when a program wants to do something that needs more rights.
//!
//! polkit decides which actions need the password. It calls this agent, and the agent shows a
//! dialog. A helper program of polkit checks the password as root, and tells polkit the result.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use anyhow::{Context, Result, anyhow, bail};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use smithay::reexports::rustix::process::getuid;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::sync::mpsc;
use zbus::Connection;
use zbus::fdo::DBusProxy;
use zbus::message::Header;
use zbus::zvariant::{OwnedValue, Value};

use super::{Secret, State, dbus};

const AUTHORITY: (&str, &str, &str) = (
    "org.freedesktop.PolicyKit1",
    "/org/freedesktop/PolicyKit1/Authority",
    "org.freedesktop.PolicyKit1.Authority",
);
/// The session of this program. If this program has no session, it is the session on the screen.
const SESSION: (&str, &str, &str) = (
    "org.freedesktop.login1",
    "/org/freedesktop/login1/session/auto",
    "org.freedesktop.login1.Session",
);
const AGENT_PATH: &str = "/dev/iceice666/tatami/polkit";
/// systemd starts the helper for each connection. polkit has this socket since version 127.
const HELPER: &str = "/run/polkit/agent-helper.socket";
const TRIES: usize = 3;

/// The question that the dialog shows.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Authentication {
    pub id: u64,
    /// The ID of the action, for example `org.freedesktop.systemd1.manage-units`.
    pub action: String,
    /// What the program wants to do.
    pub message: String,
    pub user: String,
    /// For example "Password". It is empty until the helper asks.
    pub prompt: String,
    /// The answer to the prompt is not a secret.
    pub visible: bool,
    /// For example a text about the fingerprint reader.
    pub info: Option<String>,
    pub error: Option<String>,
    /// The helper checks the answer.
    pub busy: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum AuthenticationControl {
    Answer { id: u64, text: Secret },
    Cancel { id: u64 },
}

#[derive(Clone, Default)]
pub struct Client {
    requests: Arc<Mutex<Requests>>,
    /// The dialog shows only one question at a time.
    turn: Arc<tokio::sync::Mutex<()>>,
}

#[derive(Default)]
struct Requests {
    last: u64,
    open: Vec<Request>,
}

/// The program cancels a request when it removes the request from the list.
struct Request {
    id: u64,
    /// polkit uses this text as the ID of the request.
    cookie: String,
    answers: mpsc::UnboundedSender<Secret>,
}

impl Client {
    fn requests(&self) -> MutexGuard<'_, Requests> {
        self.requests.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn open(&self, cookie: String) -> (u64, mpsc::UnboundedReceiver<Secret>) {
        let (answers, receiver) = mpsc::unbounded_channel();
        let mut requests = self.requests();
        requests.last += 1;
        let id = requests.last;
        let request = Request {
            id,
            cookie,
            answers,
        };
        requests.open.push(request);
        (id, receiver)
    }

    pub fn run(&self, control: AuthenticationControl) -> Result<()> {
        let mut requests = self.requests();
        match control {
            AuthenticationControl::Answer { id, text } => {
                let request = requests.open.iter().find(|request| request.id == id);
                let request = request.context("The program does not wait for the password now")?;
                let _ = request.answers.send(text);
            }
            AuthenticationControl::Cancel { id } => {
                requests.open.retain(|request| request.id != id);
            }
        }
        Ok(())
    }
}

/// Registers the agent. This stops with an error while another program is the agent.
pub async fn watch(state: State, client: Client) -> Result<()> {
    let connection = Connection::system().await?;
    let mut signals = dbus::signals(&connection, AUTHORITY.0).await?;
    let session = dbus::properties(&connection, SESSION).await?;
    let session: String = dbus::get(&session, "Id").context("the session has no ID")?;
    let agent = Agent {
        state,
        client: client.clone(),
        helper: HELPER.into(),
    };
    connection.object_server().at(AGENT_PATH, agent).await?;
    let subject = (
        "unix-session",
        HashMap::from([("session-id", Value::from(session))]),
    );
    let locale = std::env::var("LANG").unwrap_or_else(|_| "C".into());
    let body = (subject, locale, AGENT_PATH);
    dbus::run(&connection, AUTHORITY, "RegisterAuthenticationAgent", &body).await?;
    tracing::debug!("this program is the agent of polkit");
    while let Some(signal) = signals.next().await {
        let header = signal?.header().member().map(|name| name.to_string());
        if header.as_deref() == Some("NameOwnerChanged") {
            break;
        }
    }
    client.requests().open.clear();
    bail!("polkit stopped")
}

struct Agent {
    state: State,
    client: Client,
    helper: PathBuf,
}

#[derive(Debug, zbus::DBusError)]
#[zbus(prefix = "org.freedesktop.PolicyKit1.Error")]
enum Error {
    #[zbus(error)]
    ZBus(zbus::Error),
    Cancelled(String),
    Failed(String),
}

#[zbus::interface(name = "org.freedesktop.PolicyKit1.AuthenticationAgent")]
impl Agent {
    #[expect(clippy::too_many_arguments, reason = "polkit defines the arguments")]
    async fn begin_authentication(
        &self,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &Connection,
        action: String,
        message: String,
        _icon: String,
        _details: HashMap<String, String>,
        cookie: String,
        identities: Vec<(String, HashMap<String, OwnedValue>)>,
    ) -> Result<(), Error> {
        check_sender(&header, connection).await?;
        let accounts = tokio::fs::read_to_string("/etc/passwd").await;
        let users = identities.iter().filter_map(|(kind, values)| {
            let is_user = kind == "unix-user";
            is_user.then(|| dbus::get::<u32>(values, "uid")).flatten()
        });
        let user = choose_user(users, getuid().as_raw(), &accounts.unwrap_or_default());
        let user = user.ok_or_else(|| Error::Failed("no user can do this".into()))?;
        let question = Authentication {
            action,
            message,
            user,
            ..Authentication::default()
        };
        match self.ask(question, cookie).await {
            Ok(End::Accepted) => Ok(()),
            Ok(End::Refused) => Err(Error::Failed("the password is not correct".into())),
            Ok(End::Canceled) => Err(Error::Cancelled("the user closed the dialog".into())),
            Err(error) => {
                tracing::warn!("cannot check the password: {error:#}");
                Err(Error::Failed(format!("{error:#}")))
            }
        }
    }

    async fn cancel_authentication(
        &self,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &Connection,
        cookie: &str,
    ) -> Result<(), Error> {
        check_sender(&header, connection).await?;
        let mut requests = self.client.requests();
        requests.open.retain(|request| request.cookie != cookie);
        Ok(())
    }
}

/// Only polkit can use this agent. Another program could show a false question.
async fn check_sender(header: &Header<'_>, connection: &Connection) -> Result<(), Error> {
    let bus = DBusProxy::new(connection).await?;
    let name = AUTHORITY.0.try_into().map_err(zbus::Error::from)?;
    let owner = bus.get_name_owner(name).await;
    let owner = owner.map_err(|error| Error::Failed(error.to_string()))?;
    if header.sender().map(|sender| sender.as_str()) != Some(owner.as_str()) {
        return Err(Error::Failed("only polkit can ask".into()));
    }
    Ok(())
}

/// The name of the user who must give the password. This is the user of the session if possible.
fn choose_user(users: impl Iterator<Item = u32>, own: u32, accounts: &str) -> Option<String> {
    let users: Vec<_> = users.collect();
    let user = users.iter().find(|user| **user == own).or(users.first())?;
    let mut accounts = accounts.lines().map(|line| line.split(':'));
    accounts.find_map(|mut account| {
        let name = account.next()?;
        // The password comes between the name and the ID.
        let id: u32 = account.nth(1)?.parse().ok()?;
        (id == *user).then(|| name.to_owned())
    })
}

#[derive(Debug, PartialEq)]
enum End {
    Accepted,
    Refused,
    Canceled,
}

impl Agent {
    async fn ask(&self, mut question: Authentication, cookie: String) -> Result<End> {
        let (id, mut answers) = self.client.open(cookie.clone());
        let turn = self.client.turn.lock().await;
        question.id = id;
        let mut end = Ok(End::Refused);
        for _ in 0..TRIES {
            end = self.try_once(&mut question, &cookie, &mut answers).await;
            if !matches!(end, Ok(End::Refused)) {
                break;
            }
            question.error = Some("That was not correct. Try again.".into());
        }
        self.client.requests().open.retain(|one| one.id != id);
        self.state.update(|system| system.authentication = None);
        drop(turn);
        end
    }

    /// Checks one password.
    async fn try_once(
        &self,
        question: &mut Authentication,
        cookie: &str,
        answers: &mut mpsc::UnboundedReceiver<Secret>,
    ) -> Result<End> {
        question.busy = false;
        question.info = None;
        self.show(question);
        let stream = UnixStream::connect(&self.helper).await;
        let stream = stream.with_context(|| format!("cannot use {}", self.helper.display()))?;
        let (reader, mut writer) = stream.into_split();
        let start = format!("{}\n{cookie}\n", question.user);
        writer.write_all(start.as_bytes()).await?;
        let mut lines = BufReader::new(reader).split(b'\n');
        // The user can type the password while the helper waits for a fingerprint.
        let mut answer: Option<Secret> = None;
        let mut is_asked = false;
        loop {
            tokio::select! {
                line = lines.next_segment() => {
                    let line = line?.ok_or_else(|| anyhow!("the helper of polkit stopped"))?;
                    let line = unescape(&line);
                    let (kind, text) = line.split_once(' ').unwrap_or((&line, ""));
                    let text = text.trim();
                    match kind {
                        "PAM_PROMPT_ECHO_OFF" | "PAM_PROMPT_ECHO_ON" => {
                            is_asked = true;
                            question.visible = kind == "PAM_PROMPT_ECHO_ON";
                            question.prompt = text.trim_end_matches(':').to_owned();
                            question.info = None;
                            question.busy = false;
                        }
                        "PAM_TEXT_INFO" => question.info = Some(text.to_owned()),
                        "PAM_ERROR_MSG" => question.error = Some(text.to_owned()),
                        "SUCCESS" => return Ok(End::Accepted),
                        "FAILURE" => return Ok(End::Refused),
                        _ => tracing::debug!("the helper of polkit sent an unknown line"),
                    }
                }
                new = answers.recv() => {
                    let Some(new) = new else {
                        return Ok(End::Canceled);
                    };
                    answer = Some(new);
                    question.busy = true;
                    question.error = None;
                }
            }
            if is_asked && let Some(Secret(answer)) = answer.take() {
                is_asked = false;
                question.busy = true;
                let answer = format!("{answer}\n");
                writer.write_all(answer.as_bytes()).await?;
            }
            self.show(question);
        }
    }

    fn show(&self, question: &Authentication) {
        let question = question.clone();
        self.state
            .update(|system| system.authentication = Some(question));
    }
}

/// The helper uses `g_strescape` for its lines, so that a text with two lines stays on one line.
fn unescape(line: &[u8]) -> String {
    let mut bytes = line.iter().copied().peekable();
    let mut text = Vec::new();
    while let Some(byte) = bytes.next() {
        if byte != b'\\' {
            text.push(byte);
            continue;
        }
        text.push(match bytes.next() {
            Some(digit @ b'0'..=b'7') => {
                let mut value = u32::from(digit - b'0');
                for _ in 0..2 {
                    let Some(digit) = bytes.next_if(|byte| matches!(byte, b'0'..=b'7')) else {
                        break;
                    };
                    value = value * 8 + u32::from(digit - b'0');
                }
                value as u8
            }
            Some(b'n') => b'\n',
            Some(b't') => b'\t',
            Some(b'r' | b'b' | b'f' | b'v') => b' ',
            Some(other) => other,
            None => break,
        });
    }
    String::from_utf8_lossy(&text).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::UnixListener;

    #[test]
    fn a_text_from_the_helper_is_readable() {
        assert_eq!(
            unescape(b"PAM_TEXT_INFO a\\nb \\\"c\\\\"),
            "PAM_TEXT_INFO a\nb \"c\\"
        );
        // The bytes of a Chinese text.
        assert_eq!(unescape(b"\\345\\257\\206\\347\\242\\274:"), "密碼:");
        assert_eq!(unescape(b"end\\"), "end");
    }

    #[test]
    fn the_user_of_the_session_gives_the_password() {
        let accounts = "root:x:0:0::/root:/bin/sh\nme:x:1000:100::/home/me:/bin/fish\n";
        let choose = |users: &[u32], own| choose_user(users.iter().copied(), own, accounts);
        assert_eq!(choose(&[0, 1000], 1000).as_deref(), Some("me"));
        assert_eq!(choose(&[0], 1000).as_deref(), Some("root"));
        assert_eq!(choose(&[], 1000), None);
        assert_eq!(choose(&[5], 1000), None);
    }

    /// A helper that wants a fingerprint first, and then the password "right".
    async fn helper(listener: UnixListener) {
        while let Ok((stream, _)) = listener.accept().await {
            let mut stream = BufReader::new(stream);
            let mut start = String::new();
            for _ in 0..2 {
                stream.read_line(&mut start).await.unwrap();
            }
            assert_eq!(start, "me\ncookie\n");
            let send = "PAM_TEXT_INFO Use the reader\nPAM_PROMPT_ECHO_OFF Password: \n";
            stream.write_all(send.as_bytes()).await.unwrap();
            let mut answer = String::new();
            stream.read_line(&mut answer).await.unwrap();
            let end = if answer == "right\n" {
                "SUCCESS\n"
            } else {
                "PAM_ERROR_MSG no\nFAILURE\n"
            };
            // The agent stops to read if the user cancels.
            let _ = stream.write_all(end.as_bytes()).await;
        }
    }

    /// Gives these answers. After them, the user closes the dialog.
    async fn ask(answers: &[&str]) -> (End, State) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("socket");
        tokio::spawn(helper(UnixListener::bind(&path).unwrap()));
        let state = State::default();
        let client = Client::default();
        let agent = Agent {
            state: state.clone(),
            client: client.clone(),
            helper: path,
        };
        let user = async {
            let mut answers = answers.iter();
            let mut system = state.subscribe();
            loop {
                let is_ready = |system: &crate::system::System| {
                    let question = system.authentication.as_ref();
                    question.is_some_and(|one| one.prompt == "Password" && !one.busy)
                };
                let ready = system.wait_for(is_ready).await.unwrap().clone();
                let id = ready.authentication.unwrap().id;
                let control = match answers.next() {
                    Some(text) => AuthenticationControl::Answer {
                        id,
                        text: Secret((*text).into()),
                    },
                    None => AuthenticationControl::Cancel { id },
                };
                client.run(control).unwrap();
                system.changed().await.unwrap();
            }
        };
        let question = Authentication {
            user: "me".into(),
            ..Authentication::default()
        };
        let end = tokio::select! {
            end = agent.ask(question, "cookie".into()) => end.unwrap(),
            () = user => unreachable!(),
        };
        (end, state)
    }

    #[tokio::test]
    async fn the_user_has_three_tries() {
        let (end, state) = ask(&["wrong", "right"]).await;
        assert_eq!(end, End::Accepted);
        assert_eq!(state.get().authentication, None);
        assert_eq!(ask(&["a", "b", "c"]).await.0, End::Refused);
    }

    #[tokio::test]
    async fn the_user_can_cancel() {
        assert_eq!(ask(&[]).await.0, End::Canceled);
        assert_eq!(ask(&["wrong"]).await.0, End::Canceled);
    }
}
