/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! The page side of password autofill: a user script that finds login fields in the
//! top frame and reports them to the browser, the script that fills a login in, and
//! Touch ID.
//!
//! The user script talks to the browser through `console.log` with a marker prefix
//! (Servo has no other page→embedder channel). The payload is base64 JSON, so that
//! the console's `%` substitutions can't change it. A page can forge these messages;
//! they only ask the browser to show its own UI, which then acts on the tab's real
//! URL, never on anything the message claims.

use std::sync::Mutex;

use base64::Engine;
use block2::RcBlock;
use objc2::runtime::Bool;
use objc2_foundation::{NSError, NSString};
use objc2_local_authentication::{LAContext, LAPolicy};
use serde::Deserialize;

/// Prefix of console messages from the user script. They carry passwords and must
/// never be logged.
pub const MARKER: &str = "\u{1}servo-browser-autofill:";

/// A message from the user script.
#[derive(Debug, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum PageMessage {
    /// A login field got focus (or was clicked while focused). The rect is the field's
    /// in CSS pixels, relative to the viewport.
    Focus { field: FieldKind, x: f64, y: f64, width: f64, height: f64 },
    /// The login field lost focus, the page scrolled or the user typed: hide the offer.
    Blur,
    /// A login form was submitted with these values.
    Submit { username: String, password: String },
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub enum FieldKind {
    Username,
    Password,
}

/// Reads a console message: `None` for ordinary page output, `Some(Err)` for a
/// malformed message with our marker (which must not be logged either).
pub fn parse_message(message: &str) -> Option<Result<PageMessage, String>> {
    let payload = message.strip_prefix(MARKER)?;
    Some(
        base64::engine::general_purpose::STANDARD
            .decode(payload.trim())
            .map_err(|error| error.to_string())
            .and_then(|json| serde_json::from_slice(&json).map_err(|error| error.to_string())),
    )
}

/// The JavaScript that fills `username` and `password` into the login form the user
/// script last saw focused. Evaluates to whether it found a field.
pub fn fill_script(username: &str, password: &str) -> String {
    // JSON strings are valid JavaScript string literals.
    let quote = |text: &str| serde_json::to_string(text).expect("strings serialize");
    format!(
        "(() => {{ const autofill = window.__servoBrowserAutofill; \
         return autofill ? autofill.fill({}, {}) : false; }})()",
        quote(username),
        quote(password)
    )
}

/// Runs at document start in every frame; does its work in the top frame only.
pub const USER_SCRIPT: &str = r#"(() => {
  if (window !== window.top || window.__servoBrowserAutofill) return;
  const MARKER = "\u0001servo-browser-autofill:";
  // Taken now, before the page can replace them.
  const log = console.log.bind(console);
  const valueSetter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value").set;
  const encoder = new TextEncoder();
  const send = (message) => {
    let binary = "";
    for (const byte of encoder.encode(JSON.stringify(message))) binary += String.fromCharCode(byte);
    log(MARKER + btoa(binary));
  };

  const TEXT_TYPES = ["text", "email", "tel", ""];
  const isInput = (el) => el instanceof HTMLInputElement && !el.disabled && !el.readOnly;
  const isPassword = (el) => isInput(el) && el.type === "password";
  const isText = (el) => isInput(el) && TEXT_TYPES.includes(el.getAttribute("type") || "");
  const visible = (el) => {
    const rect = el.getBoundingClientRect();
    return rect.width > 0 && rect.height > 0 && getComputedStyle(el).visibility !== "hidden";
  };
  const scope = (el) => el.form || el.closest("form") || document;
  const passwords = (root) => [...root.querySelectorAll("input[type=password]")].filter((el) => isPassword(el) && visible(el));
  const NAME_HINT = /user|login|email|e-mail|account|jmeno|uziv/i;
  // The username field for a form: autocomplete="username", else the last text field
  // before the password field, else a field named like a username.
  const usernameField = (root, password) => {
    const fields = [...root.querySelectorAll("input")].filter((el) => isText(el) && visible(el));
    const marked = fields.find((el) => /\b(username|email)\b/.test(el.autocomplete));
    if (marked) return marked;
    if (password) {
      const before = fields.filter((el) => el.compareDocumentPosition(password) & Node.DOCUMENT_POSITION_FOLLOWING);
      if (before.length) return before[before.length - 1];
    }
    return fields.find((el) => NAME_HINT.test(el.name + " " + el.id)) || null;
  };
  const loginFieldKind = (el) => {
    if (isPassword(el)) return el.autocomplete === "new-password" ? null : "password";
    if (!isText(el)) return null;
    const root = scope(el);
    const password = passwords(root)[0];
    if (password) return usernameField(root, password) === el ? "username" : null;
    // Username-first sign-in pages have no password field yet.
    return /\b(username|email)\b/.test(el.autocomplete) || (root !== document && NAME_HINT.test(el.name + " " + el.id))
      ? "username" : null;
  };

  let field = null;
  let lastUsername = "";
  let lastSent = "";
  const offer = (el) => {
    const kind = loginFieldKind(el);
    if (!kind) return false;
    field = el;
    const rect = el.getBoundingClientRect();
    send({ type: "focus", field: kind, x: rect.left, y: rect.top, width: rect.width, height: rect.height });
    return true;
  };
  const withdraw = () => {
    if (field) send({ type: "blur" });
    field = null;
  };

  document.addEventListener("focusin", (event) => { if (!offer(event.target)) withdraw(); }, true);
  document.addEventListener("focusout", (event) => {
    if (event.target !== field) return;
    setTimeout(() => { if (document.activeElement !== field) withdraw(); }, 0);
  }, true);
  document.addEventListener("click", (event) => { if (event.target === field) offer(field); }, true);
  document.addEventListener("input", (event) => {
    if (event.target === field) withdraw();
  }, true);
  document.addEventListener("scroll", withdraw, { capture: true, passive: true });
  window.addEventListener("resize", withdraw);

  // Saving: the values of a login form when it is submitted, a button in it is
  // clicked or Enter is pressed in it (sign-in pages often never submit a form).
  const capture = (root) => {
    const filled = passwords(root).filter((el) => el.value);
    if (!filled.length) return;
    // Sign-up and change-password forms: the last field holds the new password.
    const password = filled[filled.length - 1];
    const username = usernameField(root, password);
    const message = { type: "submit", username: username ? username.value : lastUsername, password: password.value };
    const key = message.username + "\n" + message.password;
    if (key === lastSent) return;
    lastSent = key;
    send(message);
  };
  document.addEventListener("change", (event) => {
    if (isText(event.target) && loginFieldKind(event.target) === "username") lastUsername = event.target.value;
  }, true);
  document.addEventListener("submit", (event) => capture(event.target), true);
  document.addEventListener("click", (event) => {
    const button = event.target.closest && event.target.closest("button, input[type=submit], input[type=image], [role=button]");
    if (button) capture(scope(button));
  }, true);
  document.addEventListener("keydown", (event) => {
    if (event.key === "Enter" && event.target instanceof HTMLInputElement) capture(scope(event.target));
  }, true);

  const setValue = (el, value) => {
    el.focus();
    valueSetter.call(el, value);
    el.dispatchEvent(new Event("input", { bubbles: true }));
    el.dispatchEvent(new Event("change", { bubbles: true }));
  };
  const fill = (username, password) => {
    const target = field && field.isConnected ? field : document.activeElement;
    const root = target && target !== document.body ? scope(target) : document;
    const passwordField = isPassword(target) ? target : passwords(root)[0] || null;
    const usernameTarget = isText(target) ? target : usernameField(root, passwordField);
    // Filling the form must not offer to save the same login again.
    lastSent = username + "\n" + password;
    lastUsername = username;
    field = null;
    if (usernameTarget && username) setValue(usernameTarget, username);
    if (passwordField) setValue(passwordField, password);
    if (passwordField) passwordField.blur(); else if (usernameTarget) usernameTarget.blur();
    return Boolean(usernameTarget || passwordField);
  };
  Object.defineProperty(window, "__servoBrowserAutofill", { value: Object.freeze({ fill }) });
})();"#;

/// Asks the user to authenticate with Touch ID (or the login password when Touch ID is
/// unavailable) and calls `done` with the result, on a background thread.
pub fn authenticate(reason: &str, done: impl FnOnce(Result<(), String>) + Send + 'static) {
    let done = Mutex::new(Some(done));
    let reply = RcBlock::new(move |success: Bool, error: *mut NSError| {
        let result = if success.as_bool() {
            Ok(())
        } else {
            // SAFETY: LocalAuthentication passes a valid NSError or null.
            Err(unsafe { error.as_ref() }
                .map(|error| error.localizedDescription().to_string())
                .unwrap_or_else(|| "authentication failed".to_owned()))
        };
        if let Some(done) = done.lock().ok().and_then(|mut done| done.take()) {
            done(result);
        }
    });
    let context = unsafe { LAContext::new() };
    // SAFETY: the reply block is retained by LocalAuthentication until it runs.
    unsafe {
        context.evaluatePolicy_localizedReason_reply(
            LAPolicy::DeviceOwnerAuthentication,
            &NSString::from_str(reason),
            &reply,
        )
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode(json: &str) -> String {
        format!("{MARKER}{}", base64::engine::general_purpose::STANDARD.encode(json))
    }

    #[test]
    fn parses_messages() {
        assert_eq!(parse_message("hello"), None);
        assert_eq!(parse_message(&encode(r#"{"type":"blur"}"#)), Some(Ok(PageMessage::Blur)));
        assert_eq!(
            parse_message(&encode(r#"{"type":"focus","field":"password","x":1,"y":2,"width":3,"height":4}"#)),
            Some(Ok(PageMessage::Focus { field: FieldKind::Password, x: 1.0, y: 2.0, width: 3.0, height: 4.0 }))
        );
        assert_eq!(
            parse_message(&encode(r#"{"type":"submit","username":"anna","password":"50% \"off\""}"#)),
            Some(Ok(PageMessage::Submit { username: "anna".into(), password: "50% \"off\"".into() }))
        );
        assert!(matches!(parse_message(&format!("{MARKER}not base64!")), Some(Err(_))));
    }

    #[test]
    fn fill_script_quotes_values() {
        let script = fill_script("anna", "a\"b'c\\</script>\n");
        assert!(script.contains(r#"fill("anna", "a\"b'c\\</script>\n")"#), "{script}");
    }
}
