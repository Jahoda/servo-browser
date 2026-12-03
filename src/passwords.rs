/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Saved passwords: the store (the macOS Keychain, or memory for tests), which
//! accounts belong to which site, the "never save for this site" list and import of
//! the CSV file that Apple Passwords exports.
//!
//! Passwords never leave this module except through [`Store::password`], which the
//! caller uses only after the user has authenticated, and never get logged.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::path::PathBuf;

use serde::Serialize;
use url::Url;

/// Every Keychain item of ours has a service name starting with this, followed by the
/// origin the password belongs to.
const SERVICE_PREFIX: &str = "Servo Browser: ";

/// `errSecItemNotFound`: a search found nothing.
const ERR_SEC_ITEM_NOT_FOUND: i32 = -25300;

/// A saved login, without its password.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct Account {
    /// Where the password was saved, e.g. `https://accounts.example.com`.
    pub origin: String,
    pub username: String,
}

impl Account {
    /// The host shown to the user.
    pub fn host(&self) -> String {
        Url::parse(&self.origin)
            .ok()
            .and_then(|url| url.host_str().map(str::to_owned))
            .unwrap_or_else(|| self.origin.clone())
    }
}

/// The origin passwords are saved for, if the page can have saved passwords
/// (http and https only).
pub fn origin_of(url: &Url) -> Option<String> {
    matches!(url.scheme(), "http" | "https")
        .then(|| url.origin())
        .filter(|origin| origin.is_tuple())
        .map(|origin| origin.ascii_serialization())
}

/// The registrable domain ("eTLD+1") of a host, so that `accounts.example.com` and
/// `www.example.com` share passwords but `example.co.uk` and `other.co.uk` don't.
/// IP addresses and names without a public suffix are their own site.
pub fn site_of(host: &str) -> String {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    if host.parse::<std::net::IpAddr>().is_ok() || host.starts_with('[') {
        return host;
    }
    psl::domain_str(&host).map(str::to_owned).unwrap_or(host)
}

/// Whether a password saved for `saved_origin` may be offered on `page`: same site,
/// and a password saved on https is never offered to a plain http page.
pub fn offered_on(saved_origin: &str, page: &Url) -> bool {
    let (Ok(saved), Some(page_host)) = (Url::parse(saved_origin), page.host_str()) else {
        return false;
    };
    let Some(saved_host) = saved.host_str() else { return false };
    if saved.scheme() == "https" && page.scheme() != "https" {
        return false;
    }
    site_of(saved_host) == site_of(page_host)
}

/// The accounts to offer on `page`, those saved for exactly its origin first.
pub fn accounts_for(accounts: &[Account], page: &Url) -> Vec<Account> {
    let origin = origin_of(page);
    let mut matching: Vec<Account> =
        accounts.iter().filter(|account| offered_on(&account.origin, page)).cloned().collect();
    matching.sort_by_key(|account| (Some(&account.origin) != origin.as_ref(), account.username.to_lowercase()));
    matching
}

/// Where passwords are kept.
pub trait Store {
    /// A name for the debug state: `keychain` or `memory`.
    fn kind(&self) -> &'static str;
    /// Every saved account, without passwords.
    fn accounts(&self) -> Result<Vec<Account>, String>;
    /// The password of `account`. Call only after the user authenticated.
    fn password(&self, account: &Account) -> Result<String, String>;
    /// Saves a new password or replaces the one saved for the same origin and username.
    fn save(&self, account: &Account, password: &str) -> Result<(), String>;
    /// Whether filling skips Touch ID: only the memory store, which holds test data.
    fn skips_authentication(&self) -> bool {
        false
    }
}

/// Generic password items in the user's login keychain, one per origin and username.
pub struct KeychainStore;

impl KeychainStore {
    fn service(origin: &str) -> String {
        format!("{SERVICE_PREFIX}{origin}")
    }
}

impl Store for KeychainStore {
    fn kind(&self) -> &'static str {
        "keychain"
    }

    fn accounts(&self) -> Result<Vec<Account>, String> {
        use security_framework::item::{ItemClass, ItemSearchOptions, Limit};

        // Attributes only: reading them needs no permission, unlike the passwords.
        let results = match ItemSearchOptions::new()
            .class(ItemClass::generic_password())
            .load_attributes(true)
            .limit(Limit::All)
            .search()
        {
            Ok(results) => results,
            Err(error) if error.code() == ERR_SEC_ITEM_NOT_FOUND => Vec::new(),
            Err(error) => return Err(error.to_string()),
        };
        let mut accounts: Vec<Account> = results
            .iter()
            .filter_map(|result| {
                let attributes = result.simplify_dict()?;
                let origin = attributes.get("svce")?.strip_prefix(SERVICE_PREFIX)?.to_owned();
                let username = attributes.get("acct").cloned().unwrap_or_default();
                Some(Account { origin, username })
            })
            .collect();
        accounts.sort();
        accounts.dedup();
        Ok(accounts)
    }

    fn password(&self, account: &Account) -> Result<String, String> {
        let bytes = security_framework::passwords::get_generic_password(
            &Self::service(&account.origin),
            &account.username,
        )
        .map_err(|error| error.to_string())?;
        String::from_utf8(bytes).map_err(|_| "the saved password is not UTF-8".to_owned())
    }

    fn save(&self, account: &Account, password: &str) -> Result<(), String> {
        use security_framework::passwords::{PasswordOptions, set_generic_password_options};

        let mut options = PasswordOptions::new_generic_password(&Self::service(&account.origin), &account.username);
        // Shown as the item's name in Keychain Access.
        options.set_label(&format!("{} (Servo Browser)", account.host()));
        set_generic_password_options(password.as_bytes(), options).map_err(|error| error.to_string())
    }
}

/// Passwords in memory, gone when the browser quits. For automated tests with fake
/// logins: it never touches the Keychain, and filling skips Touch ID.
#[derive(Default)]
pub struct MemoryStore(RefCell<Vec<(Account, String)>>);

impl Store for MemoryStore {
    fn kind(&self) -> &'static str {
        "memory"
    }

    fn accounts(&self) -> Result<Vec<Account>, String> {
        let mut accounts: Vec<Account> = self.0.borrow().iter().map(|(account, _)| account.clone()).collect();
        accounts.sort();
        Ok(accounts)
    }

    fn password(&self, account: &Account) -> Result<String, String> {
        self.0
            .borrow()
            .iter()
            .find(|(saved, _)| saved == account)
            .map(|(_, password)| password.clone())
            .ok_or_else(|| "no such account".to_owned())
    }

    fn save(&self, account: &Account, password: &str) -> Result<(), String> {
        let mut entries = self.0.borrow_mut();
        match entries.iter_mut().find(|(saved, _)| saved == account) {
            Some(entry) => entry.1 = password.to_owned(),
            None => entries.push((account.clone(), password.to_owned())),
        }
        Ok(())
    }

    fn skips_authentication(&self) -> bool {
        true
    }
}

/// Sites the user asked never to save passwords for. Kept in a JSON file, or only in
/// memory when there is no path (tests).
#[derive(Default)]
pub struct NeverList {
    sites: BTreeSet<String>,
    path: Option<PathBuf>,
}

impl NeverList {
    pub fn default_path() -> Option<PathBuf> {
        crate::history::History::default_path().map(|path| path.with_file_name("password-never-save.json"))
    }

    pub fn load(path: Option<PathBuf>) -> Self {
        let sites = path
            .as_ref()
            .and_then(|path| std::fs::read(path).ok())
            .and_then(|data| serde_json::from_slice(&data).ok())
            .unwrap_or_default();
        Self { sites, path }
    }

    pub fn contains(&self, host: &str) -> bool {
        self.sites.contains(&site_of(host))
    }

    pub fn add(&mut self, host: &str) {
        self.sites.insert(site_of(host));
        let Some(path) = &self.path else { return };
        let result = serde_json::to_vec_pretty(&self.sites)
            .map_err(std::io::Error::other)
            .and_then(|data| {
                if let Some(parent) = path.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                std::fs::write(path, data)
            });
        if let Err(error) = result {
            eprintln!("Could not save {}: {error}", path.display());
        }
    }

    pub fn sites(&self) -> &BTreeSet<String> {
        &self.sites
    }
}

/// A login read from an import file.
#[derive(Debug, PartialEq)]
pub struct ImportedLogin {
    pub account: Account,
    pub password: String,
}

/// Reads the CSV that Apple Passwords exports (File ▸ Export All Passwords): columns
/// `Title,URL,Username,Password,Notes,OTPAuth`, found by their header names so that
/// Chrome's and Firefox's exports (`name,url,username,password,…`) work as well.
/// Rows without a web address or password are skipped; returns the logins and how
/// many rows were skipped.
pub fn parse_import(text: &str) -> Result<(Vec<ImportedLogin>, usize), String> {
    let mut rows = parse_csv(text).into_iter();
    let header = rows.next().ok_or("the file is empty")?;
    let column = |names: &[&str]| {
        header.iter().position(|title| names.iter().any(|name| title.trim().eq_ignore_ascii_case(name)))
    };
    let (Some(url), Some(username), Some(password)) =
        (column(&["URL", "url", "origin"]), column(&["Username", "login"]), column(&["Password"]))
    else {
        return Err("the file has no URL, Username and Password columns".to_owned());
    };
    let mut logins = Vec::new();
    let mut skipped = 0;
    for row in rows {
        if row.iter().all(|field| field.is_empty()) {
            continue;
        }
        let field = |index: usize| row.get(index).map(String::as_str).unwrap_or("");
        let origin = Url::parse(field(url).trim()).ok().as_ref().and_then(origin_of);
        match origin {
            Some(origin) if !field(password).is_empty() => logins.push(ImportedLogin {
                account: Account { origin, username: field(username).to_owned() },
                password: field(password).to_owned(),
            }),
            _ => skipped += 1,
        }
    }
    Ok((logins, skipped))
}

/// A small RFC 4180 reader: commas, quoted fields with `""` escapes and line breaks
/// inside quotes, CRLF or LF line ends.
fn parse_csv(text: &str) -> Vec<Vec<String>> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut rows = Vec::new();
    let mut row = Vec::new();
    let mut field = String::new();
    let mut quoted = false;
    let mut chars = text.chars().peekable();
    while let Some(char) = chars.next() {
        match (quoted, char) {
            (true, '"') if chars.peek() == Some(&'"') => {
                chars.next();
                field.push('"');
            },
            (true, '"') => quoted = false,
            (true, char) => field.push(char),
            (false, '"') if field.is_empty() => quoted = true,
            (false, ',') => row.push(std::mem::take(&mut field)),
            (false, '\r') if chars.peek() == Some(&'\n') => {},
            (false, '\n' | '\r') => {
                row.push(std::mem::take(&mut field));
                rows.push(std::mem::take(&mut row));
            },
            (false, char) => field.push(char),
        }
    }
    if !field.is_empty() || !row.is_empty() {
        row.push(field);
        rows.push(row);
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    fn account(origin: &str, username: &str) -> Account {
        Account { origin: origin.into(), username: username.into() }
    }

    fn url(text: &str) -> Url {
        Url::parse(text).unwrap()
    }

    #[test]
    fn sites_are_registrable_domains() {
        assert_eq!(site_of("accounts.example.com"), "example.com");
        assert_eq!(site_of("WWW.Example.COM."), "example.com");
        assert_eq!(site_of("a.b.example.co.uk"), "example.co.uk");
        assert_eq!(site_of("localhost"), "localhost");
        assert_eq!(site_of("127.0.0.1"), "127.0.0.1");
    }

    #[test]
    fn offers_passwords_within_the_site_only() {
        assert!(offered_on("https://accounts.example.com", &url("https://www.example.com/login")));
        assert!(!offered_on("https://example.com", &url("https://example.org/")));
        assert!(!offered_on("https://one.co.uk", &url("https://two.co.uk/")));
        // Never from https down to http, but http passwords work on https.
        assert!(!offered_on("https://example.com", &url("http://example.com/")));
        assert!(offered_on("http://example.com", &url("https://example.com/")));
        assert!(offered_on("http://127.0.0.1:8000", &url("http://127.0.0.1:8000/login")));
    }

    #[test]
    fn exact_origin_comes_first() {
        let accounts = [
            account("https://accounts.example.com", "anna"),
            account("https://example.com", "zuzana"),
            account("https://example.org", "other"),
        ];
        let offered = accounts_for(&accounts, &url("https://example.com/login"));
        assert_eq!(offered, [account("https://example.com", "zuzana"), account("https://accounts.example.com", "anna")]);
    }

    #[test]
    fn origins() {
        assert_eq!(origin_of(&url("https://example.com/a?b#c")).as_deref(), Some("https://example.com"));
        assert_eq!(origin_of(&url("http://localhost:8080/")).as_deref(), Some("http://localhost:8080"));
        assert_eq!(origin_of(&url("file:///tmp/a.html")), None);
        assert_eq!(origin_of(&url("about:blank")), None);
    }

    #[test]
    fn memory_store_saves_and_replaces() {
        let store = MemoryStore::default();
        let anna = account("https://example.com", "anna");
        store.save(&anna, "first").unwrap();
        store.save(&anna, "second").unwrap();
        assert_eq!(store.accounts().unwrap(), [anna.clone()]);
        assert_eq!(store.password(&anna).unwrap(), "second");
    }

    #[test]
    fn never_list_uses_sites() {
        let mut never = NeverList::default();
        never.add("login.example.com");
        assert!(never.contains("www.example.com"));
        assert!(!never.contains("example.org"));
    }

    #[test]
    fn reads_csv() {
        let rows = parse_csv("a,\"b,c\",\"say \"\"hi\"\"\"\r\n\"multi\nline\",,x\n");
        assert_eq!(rows, [vec!["a", "b,c", "say \"hi\""], vec!["multi\nline", "", "x"]]);
        assert_eq!(parse_csv("a,b"), [vec!["a", "b"]]);
    }

    #[test]
    fn imports_apple_passwords_export() {
        let csv = "\u{feff}Title,URL,Username,Password,Notes,OTPAuth\n\
            example.com (anna),https://example.com/login,anna,\"p,ss\"\"word\",,\n\
            Wi-Fi,,,secret,,\n\
            Note only,https://example.org/,bob,,note,\n";
        let (logins, skipped) = parse_import(csv).unwrap();
        assert_eq!(
            logins,
            [ImportedLogin { account: account("https://example.com", "anna"), password: "p,ss\"word".into() }]
        );
        assert_eq!(skipped, 2);
    }

    #[test]
    fn imports_chrome_export() {
        let csv = "name,url,username,password,note\nex,https://www.example.com/,anna,pw,\n";
        let (logins, _) = parse_import(csv).unwrap();
        assert_eq!(logins[0].account, account("https://www.example.com", "anna"));
        assert!(parse_import("a,b\n1,2\n").is_err());
    }
}
