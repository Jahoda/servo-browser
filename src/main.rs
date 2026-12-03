/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Minimal web browser built on the Servo engine with a native macOS Liquid Glass interface.
//!
//! Usage: `cargo run -- [--unpinned] [URL or search terms]`
//!
//! `--unpinned` starts with the sidebar unpinned. With `BROWSER_DEBUG=<socket path>`
//! the browser answers debug commands on that Unix socket (see `debug.rs`).

#[cfg(not(target_os = "macos"))]
compile_error!("The browser interface uses AppKit (Liquid Glass) and runs only on macOS.");

mod address;
mod app;
mod autofill;
mod chrome;
mod debug;
mod history;
mod input;
mod layout;
mod password_ui;
mod passwords;
mod suggestions;

use std::error::Error;

use winit::event_loop::EventLoop;

use crate::app::{App, AppEvent};

fn main() -> Result<(), Box<dyn Error>> {
    rustls::crypto::aws_lc_rs::default_provider()
        .install_default()
        .expect("Failed to install crypto provider");

    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let unpinned = args.iter().any(|arg| arg == "--unpinned");
    args.retain(|arg| arg != "--unpinned");
    let start_url = (!args.is_empty()).then(|| address::resolve(&args.join(" ")));

    let event_loop = EventLoop::<AppEvent>::with_user_event().build()?;
    if let Some(path) = std::env::var_os("BROWSER_DEBUG").filter(|path| !path.is_empty()) {
        debug::start(path.as_ref(), event_loop.create_proxy())?;
    }
    let mut app = App::new(&event_loop, start_url, !unpinned);
    event_loop.run_app(&mut app)?;
    Ok(())
}
