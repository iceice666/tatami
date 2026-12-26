//! The client of greetd. This service runs as root. It checks the password and starts the session.
//!
//! Each message is a length of 4 bytes in the byte order of the computer, and then JSON.

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

use super::sessions::Session;
use super::{Notes, WRONG};

pub const SOCKET_ENV: &str = "GREETD_SOCK";
const MAX_SIZE: usize = 1 << 20;

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Request<'a> {
    CreateSession { username: &'a str },
    PostAuthMessageResponse { response: Option<&'a str> },
    StartSession { cmd: [&'a str; 1], env: Vec<String> },
    CancelSession,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Answer {
    Success,
    Error {
        error_type: ErrorKind,
        description: String,
    },
    AuthMessage {
        auth_message_type: MessageKind,
        auth_message: String,
    },
}

#[derive(Debug, PartialEq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ErrorKind {
    Error,
    AuthError,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
enum MessageKind {
    Visible,
    Secret,
    Info,
    Error,
}

/// Checks the password, and tells greetd to start the session after this program ends.
pub fn log_in(
    user: &str,
    password: String,
    session: &Session,
    notes: &Notes,
) -> Result<(), String> {
    let path = std::env::var_os(SOCKET_ENV).unwrap_or_default();
    let mut greetd =
        UnixStream::connect(path).map_err(|error| format!("Cannot connect to greetd: {error}"))?;
    talk(&mut greetd, user, password, session, notes)
        .unwrap_or_else(|error| Err(format!("Cannot talk to greetd: {error:#}")))
}

/// The outer error is a problem of the connection. The inner error is the answer of greetd.
fn talk(
    greetd: &mut (impl Read + Write),
    user: &str,
    password: String,
    session: &Session,
    notes: &Notes,
) -> Result<Result<(), String>> {
    // A login screen that crashed can leave a session. greetd accepts only one.
    ask(greetd, &Request::CancelSession)?;
    let mut password = Some(password);
    let mut answer = ask(greetd, &Request::CreateSession { username: user })?;
    loop {
        let (kind, text) = match answer {
            Answer::Success => break,
            Answer::Error {
                error_type,
                description,
            } => return Ok(Err(describe(&error_type, description))),
            Answer::AuthMessage {
                auth_message_type,
                auth_message,
            } => (auth_message_type, auth_message),
        };
        let response = match kind {
            MessageKind::Info | MessageKind::Error => {
                notes.show(&text);
                None
            }
            // For example, the user must choose a new password.
            MessageKind::Visible => return Ok(Err(cannot_answer(greetd, &text)?)),
            MessageKind::Secret => match password.take() {
                Some(password) => Some(password),
                None => return Ok(Err(cannot_answer(greetd, &text)?)),
            },
        };
        let response = response.as_deref();
        answer = ask(greetd, &Request::PostAuthMessageResponse { response })?;
    }
    let mut env = vec!["XDG_SESSION_TYPE=wayland".to_owned()];
    if let Some(desktop) = session.desktops.first() {
        env.push(format!(
            "XDG_CURRENT_DESKTOP={}",
            session.desktops.join(":")
        ));
        env.push(format!("XDG_SESSION_DESKTOP={desktop}"));
    }
    let start = Request::StartSession {
        cmd: [&session.command],
        env,
    };
    Ok(match ask(greetd, &start)? {
        Answer::Success => Ok(()),
        Answer::Error { description, .. } => {
            Err(format!("Cannot start the session: {description}"))
        }
        Answer::AuthMessage { auth_message, .. } => Err(auth_message),
    })
}

fn cannot_answer(greetd: &mut (impl Read + Write), question: &str) -> Result<String> {
    ask(greetd, &Request::CancelSession)?;
    let question = question.trim();
    Ok(format!(
        "This screen cannot answer \"{question}\". Log in on a console."
    ))
}

fn describe(kind: &ErrorKind, description: String) -> String {
    match kind {
        ErrorKind::AuthError => WRONG.into(),
        ErrorKind::Error => description,
    }
}

fn ask(greetd: &mut (impl Read + Write), request: &Request) -> Result<Answer> {
    let json = serde_json::to_vec(request)?;
    greetd.write_all(&u32::try_from(json.len())?.to_ne_bytes())?;
    greetd.write_all(&json)?;
    let mut size = [0; 4];
    greetd.read_exact(&mut size).context("no answer")?;
    let size = usize::try_from(u32::from_ne_bytes(size))?;
    ensure!(size <= MAX_SIZE, "the answer is too long");
    let mut json = vec![0; size];
    greetd.read_exact(&mut json)?;
    Ok(serde_json::from_slice(&json)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    /// Runs a login with these answers of greetd. Returns the result and the requests.
    fn log_in(answers: &[Value]) -> (Result<(), String>, Vec<Value>, Notes) {
        let (mut client, mut server) = UnixStream::pair().unwrap();
        let answers = answers.to_vec();
        let server = std::thread::spawn(move || {
            let mut requests = Vec::new();
            for answer in answers {
                let mut size = [0; 4];
                server.read_exact(&mut size).unwrap();
                let mut json = vec![0; u32::from_ne_bytes(size) as usize];
                server.read_exact(&mut json).unwrap();
                requests.push(serde_json::from_slice(&json).unwrap());
                let json = answer.to_string();
                server
                    .write_all(&(json.len() as u32).to_ne_bytes())
                    .unwrap();
                server.write_all(json.as_bytes()).unwrap();
            }
            requests
        });
        let session = Session {
            id: "tatami".into(),
            name: "Tatami".into(),
            command: "tatami-session".into(),
            desktops: vec!["tatami".into()],
        };
        let notes = Notes::default();
        let result = talk(&mut client, "me", "abc".into(), &session, &notes).unwrap();
        (result, server.join().unwrap(), notes)
    }

    fn success() -> Value {
        json!({"type": "success"})
    }

    fn question(kind: &str, text: &str) -> Value {
        json!({"type": "auth_message", "auth_message_type": kind, "auth_message": text})
    }

    #[test]
    fn a_correct_password_starts_the_session() {
        let (result, requests, notes) = log_in(&[
            json!({"type": "error", "error_type": "error", "description": "no session"}),
            question("info", "Place your finger"),
            question("secret", "Password:"),
            success(),
            success(),
        ]);
        assert_eq!(result, Ok(()));
        assert_eq!(notes.take().as_deref(), Some("Place your finger"));
        assert_eq!(
            requests[1],
            json!({"type": "create_session", "username": "me"})
        );
        assert_eq!(requests[2]["response"], Value::Null);
        assert_eq!(requests[3]["response"], "abc");
        assert_eq!(requests[4]["cmd"], json!(["tatami-session"]));
        assert!(
            requests[4]["env"]
                .as_array()
                .unwrap()
                .contains(&json!("XDG_CURRENT_DESKTOP=tatami"))
        );
    }

    #[test]
    fn a_wrong_password_starts_nothing() {
        let error = json!({"type": "error", "error_type": "auth_error", "description": "AUTH_ERR"});
        let answers = [success(), question("secret", "Password:"), error];
        let (result, requests, _) = log_in(&answers);
        assert_eq!(result, Err(WRONG.into()));
        assert_eq!(requests.len(), 3);
    }

    #[test]
    fn the_password_answers_only_one_question() {
        let (result, requests, _) = log_in(&[
            success(),
            question("secret", "Password:"),
            question("secret", "New password:"),
            success(),
        ]);
        assert!(result.unwrap_err().contains("New password:"));
        assert_eq!(requests[3], json!({"type": "cancel_session"}));
    }
}
