/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Debug socket for development: with `BROWSER_DEBUG=<socket path>` the browser
//! listens on a Unix socket, reads one command per connection and answers with one
//! line of JSON. It lets tools inspect the chrome state and simulate the pointer
//! without driving the real mouse. `scripts/debug.sh` is the client.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

use winit::event_loop::EventLoopProxy;

use crate::app::AppEvent;

/// How long a connection waits for the browser to answer (page scripts and
/// screenshots answer asynchronously).
const REPLY_TIMEOUT: Duration = Duration::from_secs(30);

pub const HELP: &str = "\
state                 chrome state, layout, tabs and window as JSON
pointer X Y           simulate the pointer moving to X, Y (points, top-left origin)
leave [left] [top]    simulate the pointer leaving the window past those edges
click X Y             click the page at window point X, Y
toggle                pin or unpin the sidebar (⇧⌘L)
focus-address         focus the address field (⌘L)
type TEXT             type TEXT into the address field (suggestions appear)
key up|down|enter|escape|backspace   press a key in the address field
unfocus               give keyboard focus back to the page
open TEXT             load a URL or search in the active tab
back | forward | reload
new-tab | select N | close N
resize W H            resize the window content to W × H points
js SCRIPT             evaluate JavaScript in the active tab
screenshot PATH       save the page (without chrome) as PNG
passwords             saved logins (no passwords), never-save sites, password UI
password-add URL USER PASSWORD   save a test login (memory store only)
password-import PATH  import a CSV export (memory store only)
password-pick N       click login N in the offer under a login field
password-prompt save|not-now|never   answer the save prompt
help                  this text";

/// A parsed debug command.
#[derive(Debug, PartialEq)]
pub enum Command {
    Help,
    State,
    Pointer { x: f64, y: f64 },
    Leave { left: bool, top: bool },
    Click { x: f64, y: f64 },
    Toggle,
    FocusAddress,
    Type(String),
    Key(String),
    Unfocus,
    Open(String),
    Back,
    Forward,
    Reload,
    NewTab,
    Select(usize),
    Close(usize),
    Resize { width: f64, height: f64 },
    Js(String),
    Screenshot(PathBuf),
    Passwords,
    PasswordAdd { url: String, username: String, password: String },
    PasswordImport(PathBuf),
    PasswordPick(usize),
    PasswordPrompt(String),
}

pub fn parse(line: &str) -> Result<Command, String> {
    let line = line.trim();
    let (name, rest) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
    let rest = rest.trim();
    let args: Vec<&str> = rest.split_whitespace().collect();
    let number = |index: usize| -> Result<f64, String> {
        args.get(index)
            .ok_or_else(|| format!("{name}: missing argument {}", index + 1))?
            .parse::<f64>()
            .map_err(|error| format!("{name}: {error}"))
    };
    let text = || {
        if rest.is_empty() { Err(format!("{name}: missing argument")) } else { Ok(rest.to_owned()) }
    };
    Ok(match name {
        "" | "help" => Command::Help,
        "state" => Command::State,
        "pointer" => Command::Pointer { x: number(0)?, y: number(1)? },
        "leave" => Command::Leave { left: args.contains(&"left"), top: args.contains(&"top") },
        "click" => Command::Click { x: number(0)?, y: number(1)? },
        "toggle" => Command::Toggle,
        "focus-address" => Command::FocusAddress,
        "type" => Command::Type(text()?),
        "key" => Command::Key(text()?),
        "unfocus" => Command::Unfocus,
        "open" => Command::Open(text()?),
        "back" => Command::Back,
        "forward" => Command::Forward,
        "reload" => Command::Reload,
        "new-tab" => Command::NewTab,
        "select" => Command::Select(number(0)? as usize),
        "close" => Command::Close(number(0)? as usize),
        "resize" => Command::Resize { width: number(0)?, height: number(1)? },
        "js" => Command::Js(text()?),
        "screenshot" => Command::Screenshot(PathBuf::from(text()?)),
        "passwords" => Command::Passwords,
        "password-add" => match args[..] {
            [url, username, password] => {
                Command::PasswordAdd { url: url.into(), username: username.into(), password: password.into() }
            },
            _ => return Err("password-add URL USER PASSWORD".into()),
        },
        "password-import" => Command::PasswordImport(PathBuf::from(text()?)),
        "password-pick" => Command::PasswordPick(number(0)? as usize),
        "password-prompt" => Command::PasswordPrompt(text()?),
        _ => return Err(format!("unknown command {name:?}; try help")),
    })
}

/// A command from the socket; the browser answers through `reply` with one JSON line.
#[derive(Debug)]
pub struct Request {
    pub line: String,
    pub reply: Reply,
}

/// Sends the answer to a [`Request`] back to its connection.
#[derive(Clone, Debug)]
pub struct Reply(mpsc::Sender<String>);

impl Reply {
    pub fn ok(&self, value: serde_json::Value) {
        // The connection may have timed out and gone.
        let _ = self.0.send(value.to_string());
    }

    pub fn error(&self, message: impl std::fmt::Display) {
        self.ok(serde_json::json!({ "error": message.to_string() }));
    }
}

/// Starts listening on `path` on a background thread; requests reach the browser as
/// [`AppEvent::Debug`].
pub fn start(path: &Path, proxy: EventLoopProxy<AppEvent>) -> std::io::Result<()> {
    // A socket left over from a previous run would make `bind` fail.
    let _ = std::fs::remove_file(path);
    let listener = UnixListener::bind(path)?;
    eprintln!("Debug socket: {}", path.display());
    std::thread::Builder::new().name("debug-socket".into()).spawn(move || {
        for stream in listener.incoming().flatten() {
            if let Err(error) = serve(stream, &proxy) {
                eprintln!("Debug socket: {error}");
            }
        }
    })?;
    Ok(())
}

fn serve(stream: UnixStream, proxy: &EventLoopProxy<AppEvent>) -> std::io::Result<()> {
    let mut line = String::new();
    BufReader::new(&stream).read_line(&mut line)?;
    let (sender, receiver) = mpsc::channel();
    let request = Request { line, reply: Reply(sender) };
    let answer = if proxy.send_event(AppEvent::Debug(request)).is_err() {
        r#"{"error":"the browser is shutting down"}"#.to_owned()
    } else {
        receiver
            .recv_timeout(REPLY_TIMEOUT)
            .unwrap_or_else(|_| r#"{"error":"no answer from the browser"}"#.to_owned())
    };
    let mut stream = stream;
    writeln!(stream, "{answer}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_commands() {
        assert_eq!(parse("state\n"), Ok(Command::State));
        assert_eq!(parse(""), Ok(Command::Help));
        assert_eq!(parse("pointer 3 400.5"), Ok(Command::Pointer { x: 3.0, y: 400.5 }));
        assert_eq!(parse("leave left"), Ok(Command::Leave { left: true, top: false }));
        assert_eq!(parse("leave"), Ok(Command::Leave { left: false, top: false }));
        assert_eq!(parse("open rust web engine"), Ok(Command::Open("rust web engine".into())));
        assert_eq!(parse("js document.title"), Ok(Command::Js("document.title".into())));
        assert_eq!(parse("select 2"), Ok(Command::Select(2)));
    }

    #[test]
    fn rejects_bad_commands() {
        assert!(parse("pointer 3").is_err());
        assert!(parse("pointer x 3").is_err());
        assert!(parse("open").is_err());
        assert!(parse("fly").is_err());
    }
}
