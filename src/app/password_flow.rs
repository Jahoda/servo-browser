/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Password autofill in the browser: offering saved logins on a focused login field,
//! filling one after Touch ID, saving submitted logins and importing a CSV export.
//!
//! Safety rules: a password is read from the store only to fill it after the user
//! picked a login and authenticated, or to compare a submitted one; it is filled only
//! into the top frame of the tab it was asked for, while that tab still shows the
//! login's site; and it never reaches a log or the debug socket.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use block2::RcBlock;
use objc2::MainThreadMarker;
use objc2_app_kit::{NSAlert, NSModalResponseOK, NSOpenPanel};
use objc2_foundation::NSString;
use serde_json::json;
use servo::{WebView, WebViewId};
use url::Url;
use winit::dpi::LogicalSize;
use winit::event_loop::EventLoopProxy;

use super::{AppEvent, Browser, UiCommand};
use crate::autofill::{self, PageMessage};
use crate::chrome::rect;
use crate::password_ui::{PasswordAction, PromptText};
use crate::passwords::{self, Account, KeychainStore, MemoryStore, NeverList, Store};

/// A submitted login waiting for the user's answer to the save prompt. Deliberately
/// not `Debug`: it holds a password.
struct PendingSave {
    account: Account,
    password: String,
}

pub struct Passwords {
    store: Box<dyn Store>,
    /// Every saved account, read from the store when first needed.
    accounts: RefCell<Option<Vec<Account>>>,
    never: RefCell<NeverList>,
    /// The tab the visible offer belongs to.
    offer_tab: Cell<Option<WebViewId>>,
    pending: RefCell<Option<PendingSave>>,
}

impl Passwords {
    /// The Keychain, or memory with `BROWSER_PASSWORD_STORE=memory` (tests: fake
    /// logins only, no Touch ID, and the never-save list isn't written to disk).
    pub fn from_env() -> Self {
        let memory = std::env::var("BROWSER_PASSWORD_STORE").is_ok_and(|store| store == "memory");
        let (store, never): (Box<dyn Store>, _) = if memory {
            (Box::new(MemoryStore::default()), NeverList::load(None))
        } else {
            (Box::new(KeychainStore), NeverList::load(NeverList::default_path()))
        };
        Self {
            store,
            accounts: RefCell::default(),
            never: RefCell::new(never),
            offer_tab: Cell::new(None),
            pending: RefCell::default(),
        }
    }

    fn accounts(&self) -> Vec<Account> {
        let mut cached = self.accounts.borrow_mut();
        if cached.is_none() {
            *cached = Some(self.store.accounts().unwrap_or_else(|error| {
                eprintln!("Could not read saved passwords: {error}");
                Vec::new()
            }));
        }
        cached.clone().unwrap_or_default()
    }

    fn changed(&self) {
        self.accounts.replace(None);
    }

    fn save(&self, account: &Account, password: &str) -> Result<(), String> {
        let result = self.store.save(account, password);
        self.changed();
        result
    }
}

impl Browser {
    /// A console message from the autofill user script.
    pub(super) fn handle_page_message(&self, webview: &WebView, message: PageMessage) {
        if !self.is_active(webview) {
            return;
        }
        let ui = self.chrome.passwords();
        match message {
            PageMessage::Focus { x, y, width, height, .. } => {
                let Some(url) = webview.url() else { return };
                let accounts = passwords::accounts_for(&self.passwords.accounts(), &url);
                if accounts.is_empty() {
                    return ui.hide_offer();
                }
                // CSS pixels of the viewport → points of the window.
                let scale = self.window.scale_factor();
                let zoom = f64::from(webview.page_zoom());
                let (origin, _) = self.page_rect.get();
                let field = rect(
                    origin.x / scale + x * zoom,
                    origin.y / scale + y * zoom,
                    width * zoom,
                    height * zoom,
                );
                let size: LogicalSize<f64> = self.window.inner_size().to_logical(scale);
                ui.show_offer(accounts, field, size.width, size.height);
                self.passwords.offer_tab.set(Some(webview.id()));
            },
            PageMessage::Blur => self.hide_password_offer(),
            PageMessage::Submit { username, password } => self.offer_to_save(webview, username, password),
        }
    }

    pub(super) fn hide_password_offer(&self) {
        self.chrome.passwords().hide_offer();
        self.passwords.offer_tab.set(None);
    }

    /// Drops the save prompt (another tab was selected or the tab closed).
    pub(super) fn dismiss_password_prompt(&self) {
        self.chrome.passwords().hide_prompt();
        self.passwords.pending.replace(None);
    }

    fn offer_to_save(&self, webview: &WebView, username: String, password: String) {
        let Some(url) = webview.url() else { return };
        let (Some(origin), Some(host)) = (passwords::origin_of(&url), url.host_str()) else { return };
        if password.is_empty() || self.passwords.never.borrow().contains(host) {
            return;
        }
        // The same login saved anywhere on the site is updated, not saved twice.
        let existing = passwords::accounts_for(&self.passwords.accounts(), &url)
            .into_iter()
            .find(|account| account.username == username);
        let update = match &existing {
            Some(account) => match self.passwords.store.password(account) {
                Ok(saved) if saved == password => return,
                _ => true,
            },
            None => false,
        };
        let account = existing.unwrap_or(Account { origin, username });
        let size: LogicalSize<f64> = self.window.inner_size().to_logical(self.window.scale_factor());
        self.chrome.passwords().show_prompt(
            &PromptText { update, username: account.username.clone(), host: account.host() },
            size.width,
        );
        self.passwords.pending.replace(Some(PendingSave { account, password }));
    }

    pub(super) fn handle_password_action(&self, action: PasswordAction) {
        match action {
            PasswordAction::Fill(index) => {
                let ui = self.chrome.passwords();
                let (Some(account), Some(tab)) = (ui.offered(index), self.active_tab()) else { return };
                if self.passwords.offer_tab.get() != Some(tab.id()) {
                    return;
                }
                self.hide_password_offer();
                if self.passwords.store.skips_authentication() {
                    return self.fill_password(tab.id(), account, Ok(()));
                }
                let proxy: EventLoopProxy<AppEvent> = self.proxy.clone();
                let tab_id = tab.id();
                let reason = format!("vyplnit heslo pro {}", account.host());
                autofill::authenticate(&reason, move |result| {
                    let _ = proxy.send_event(AppEvent::PasswordAuthenticated { tab: tab_id, account, result });
                });
            },
            PasswordAction::Save => {
                self.chrome.passwords().hide_prompt();
                if let Some(pending) = self.passwords.pending.take() {
                    if let Err(error) = self.passwords.save(&pending.account, &pending.password) {
                        eprintln!("Could not save the password: {error}");
                        self.alert("Heslo se nepodařilo uložit", &error);
                    }
                }
            },
            PasswordAction::NotNow => self.dismiss_password_prompt(),
            PasswordAction::Never => {
                if let Some(pending) = self.passwords.pending.take() {
                    self.passwords.never.borrow_mut().add(&pending.account.host());
                }
                self.chrome.passwords().hide_prompt();
            },
        }
    }

    /// Fills `account` into `tab` once the user authenticated.
    pub(super) fn fill_password(&self, tab: WebViewId, account: Account, result: Result<(), String>) {
        if let Err(error) = result {
            // Cancelled or failed: nothing to fill.
            eprintln!("Autofill not authorized: {error}");
            return;
        }
        let Some(webview) = self.tabs.borrow().iter().find(|webview| webview.id() == tab).cloned() else { return };
        // The tab may have navigated elsewhere while Touch ID was up.
        if !webview.url().is_some_and(|url| passwords::offered_on(&account.origin, &url)) {
            return;
        }
        let password = match self.passwords.store.password(&account) {
            Ok(password) => password,
            Err(error) => {
                eprintln!("Could not read the saved password: {error}");
                return;
            },
        };
        webview.evaluate_javascript(autofill::fill_script(&account.username, &password), |result| {
            if let Err(error) = result {
                eprintln!("Autofill failed: {error:?}");
            }
        });
    }

    /// Soubor ▸ Importovat hesla…: asks for the CSV file in a sheet.
    pub(super) fn choose_password_import(&self) {
        let mtm = MainThreadMarker::new().expect("main thread");
        let panel = NSOpenPanel::openPanel(mtm);
        panel.setCanChooseDirectories(false);
        panel.setAllowsMultipleSelection(false);
        panel.setMessage(Some(&NSString::from_str(
            "Vyberte CSV soubor s hesly (Hesla ▸ Soubor ▸ Exportovat všechna hesla).",
        )));
        let proxy = self.proxy.clone();
        let chosen = panel.clone();
        let handler = RcBlock::new(move |response| {
            if response != NSModalResponseOK {
                return;
            }
            let path = chosen.URL().and_then(|url| url.path()).map(|path| PathBuf::from(path.to_string()));
            if let Some(path) = path {
                let _ = proxy.send_event(AppEvent::Ui(UiCommand::ImportPasswordsFrom(path)));
            }
        });
        panel.beginSheetModalForWindow_completionHandler(self.chrome.window(), &handler);
    }

    /// Imports the logins of a CSV export; returns how many were saved and skipped.
    pub(super) fn import_passwords(&self, path: &Path) -> Result<(usize, usize), String> {
        let text = std::fs::read_to_string(path).map_err(|error| error.to_string())?;
        let (logins, skipped) = passwords::parse_import(&text)?;
        let mut saved = 0;
        for login in &logins {
            match self.passwords.store.save(&login.account, &login.password) {
                Ok(()) => saved += 1,
                Err(error) => eprintln!("Could not import a login for {}: {error}", login.account.origin),
            }
        }
        self.passwords.changed();
        Ok((saved, skipped + logins.len() - saved))
    }

    pub(super) fn import_passwords_and_report(&self, path: &Path) {
        match self.import_passwords(path) {
            Ok((saved, skipped)) => {
                let skipped = if skipped > 0 { format!(" Přeskočeno: {skipped}.") } else { String::new() };
                self.alert(
                    &format!("Importováno hesel: {saved}"),
                    &format!(
                        "Uloženo do Klíčenky.{skipped} Exportovaný soubor obsahuje hesla nešifrovaně, \
                         smažte ho (a vysypte koš)."
                    ),
                );
            },
            Err(error) => self.alert("Hesla se nepodařilo importovat", &error),
        }
    }

    fn alert(&self, title: &str, text: &str) {
        let mtm = MainThreadMarker::new().expect("main thread");
        let alert = NSAlert::new(mtm);
        alert.setMessageText(&NSString::from_str(title));
        alert.setInformativeText(&NSString::from_str(text));
        alert.beginSheetModalForWindow_completionHandler(self.chrome.window(), None);
    }

    /// For the debug socket's `passwords` command: accounts and sites, no passwords.
    pub(super) fn passwords_debug_state(&self) -> serde_json::Value {
        json!({
            "store": self.passwords.store.kind(),
            "accounts": self.passwords.accounts(),
            "never_save": self.passwords.never.borrow().sites(),
            "pending_save": self.passwords.pending.borrow().as_ref().map(|pending| &pending.account),
            "ui": self.chrome.passwords().debug_state(),
        })
    }

    /// Debug socket `password-add`: memory store only, for seeding tests.
    pub(super) fn add_test_password(&self, url: &str, username: &str, password: &str) -> Result<(), String> {
        if self.passwords.store.kind() != "memory" {
            return Err("password-add works only with BROWSER_PASSWORD_STORE=memory".into());
        }
        let url = Url::parse(url).map_err(|error| error.to_string())?;
        let origin = passwords::origin_of(&url).ok_or("not an http(s) URL")?;
        self.passwords.save(&Account { origin, username: username.into() }, password)
    }

    /// Debug socket `password-import`: memory store only.
    pub(super) fn import_test_passwords(&self, path: &Path) -> Result<(usize, usize), String> {
        if self.passwords.store.kind() != "memory" {
            return Err("password-import works only with BROWSER_PASSWORD_STORE=memory; use Soubor ▸ Importovat hesla…".into());
        }
        self.import_passwords(path)
    }
}

/// The user script for every tab.
pub fn user_content(servo: &servo::Servo) -> Rc<servo::UserContentManager> {
    let manager = servo::UserContentManager::new(servo);
    manager.add_script(Rc::new(servo::UserScript::from(autofill::USER_SCRIPT)));
    Rc::new(manager)
}
