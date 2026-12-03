/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Address bar logic: turning user input into a URL, and the new tab page.

use url::Url;

const SEARCH_URL: &str = "https://duckduckgo.com/html/";

/// Marker in the new tab page's data URL, used to recognise it.
const NEW_TAB_MARKER: &str = "servo-browser-new-tab";

/// Turns address bar input into a URL: a full URL, a bare domain or a web search.
pub fn resolve(input: &str) -> Url {
    let input = input.trim();
    if input.is_empty() {
        return new_tab_url();
    }

    if let Ok(url) = Url::parse(input) {
        if matches!(url.scheme(), "http" | "https" | "file" | "data" | "about") {
            return url;
        }
    }

    let looks_like_host = !input.contains(char::is_whitespace)
        && (input.contains('.') || input.starts_with("localhost"));
    if looks_like_host {
        let scheme = if input.starts_with("localhost") || input.starts_with("127.") {
            "http"
        } else {
            "https"
        };
        if let Ok(url) = Url::parse(&format!("{scheme}://{input}")) {
            return url;
        }
    }

    let mut url = Url::parse(SEARCH_URL).expect("valid search URL");
    url.query_pairs_mut().append_pair("q", input);
    url
}

/// An empty page for new tabs; the address field gets focus instead.
pub fn new_tab_url() -> Url {
    let html = format!(
        "<!DOCTYPE html><meta charset=utf-8><meta name={NEW_TAB_MARKER}>\
         <title>Nový panel</title>\
         <style>html{{height:100%;background:#fbfbfd}}\
         @media (prefers-color-scheme:dark){{html{{background:#1c1c1e}}}}</style>"
    );
    let encoded: String = url::form_urlencoded::byte_serialize(html.as_bytes())
        .collect::<String>()
        .replace('+', "%20");
    Url::parse(&format!("data:text/html;charset=utf-8,{encoded}")).expect("valid data URL")
}

pub fn is_new_tab_page(url: &Url) -> bool {
    url.scheme() == "data" && url.as_str().contains(NEW_TAB_MARKER)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_full_urls() {
        assert_eq!(resolve("https://servo.org/").as_str(), "https://servo.org/");
    }

    #[test]
    fn resolves_bare_domains() {
        assert_eq!(resolve("servo.org").as_str(), "https://servo.org/");
        assert_eq!(resolve("localhost:8080").as_str(), "http://localhost:8080/");
    }

    #[test]
    fn resolves_search_terms() {
        let url = resolve("rust web engine");
        assert_eq!(url.host_str(), Some("duckduckgo.com"));
        assert!(url.as_str().contains("q=rust+web+engine"));
    }

    #[test]
    fn recognises_new_tab_page() {
        assert!(is_new_tab_page(&new_tab_url()));
        assert!(is_new_tab_page(&resolve("")));
        assert!(!is_new_tab_page(&resolve("servo.org")));
    }
}
