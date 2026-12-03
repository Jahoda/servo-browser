/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! The application: one window with native chrome, tabs (Servo `WebView`s) and shortcuts.

mod password_flow;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;

use euclid::Scale;
use objc2::rc::Retained;
use objc2_app_kit::NSImage;
use objc2_foundation::NSRect;
use servo::{
    ConsoleLogLevel, CreateNewWebViewRequest, Cursor, DevicePoint, EventLoopWaker, InputEvent, LoadStatus,
    MouseLeftViewportEvent, MouseMoveEvent, Preferences, RenderingContext, Servo, ServoBuilder, UserContentManager,
    WebView, WebViewBuilder, WebViewDelegate, WebViewId, WindowRenderingContext,
};
use serde_json::json;
use url::Url;
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalSize, PhysicalPosition, PhysicalSize};
use winit::event::{ElementState, KeyEvent, WindowEvent};
use winit::event_loop::{ActiveEventLoop, EventLoop, EventLoopProxy};
use winit::keyboard::{Key, ModifiersState, NamedKey};
use winit::platform::macos::WindowAttributesExtMacOS;
use winit::raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawWindowHandle};
use winit::window::{Window, WindowId};

use crate::chrome::{self, Chrome, NavState, TabInfo};
use crate::debug::{self, Command};
use crate::history::{self, History};
use crate::password_ui::PasswordAction;
use crate::passwords::Account;
use crate::autofill;
use password_flow::Passwords;
use crate::suggestions::MAX_SUGGESTIONS;
use crate::{address, input};

const APP_NAME: &str = "Servo Browser";
const ZOOM_STEP: f32 = 1.1;

/// Events delivered through the winit event loop.
#[derive(Debug)]
pub enum AppEvent {
    /// Servo has work to do.
    Wake,
    /// A native control was used.
    Ui(UiCommand),
    /// A command from the debug socket (`BROWSER_DEBUG`).
    Debug(debug::Request),
    /// Touch ID answered for filling `account` into `tab`.
    PasswordAuthenticated { tab: WebViewId, account: Account, result: Result<(), String> },
}

#[derive(Debug)]
pub enum UiCommand {
    Navigate(String),
    Back,
    Forward,
    Reload,
    NewTab,
    SelectTab(usize),
    CloseTab(usize),
    ToggleSidebar,
    SidebarAnimationDone,
    FocusAddress,
    CloseActiveTab,
    /// The address field text was typed; `complete` asks for inline completion (not
    /// after deleting).
    AddressEdited { text: String, complete: bool },
    /// Esc in the address field with no suggestions shown: give up editing.
    AddressCancelled,
    /// A click in the saved-logins offer or the save prompt.
    Password(PasswordAction),
    /// Soubor ▸ Importovat hesla…
    ImportPasswords,
    /// The CSV file chosen for the import.
    ImportPasswordsFrom(PathBuf),
}

#[derive(Clone)]
pub struct Waker(EventLoopProxy<AppEvent>);

impl EventLoopWaker for Waker {
    fn clone_box(&self) -> Box<dyn EventLoopWaker> {
        Box::new(self.clone())
    }

    fn wake(&self) {
        // Fails only when the event loop has already exited.
        let _ = self.0.send_event(AppEvent::Wake);
    }
}

pub enum App {
    Initial {
        proxy: EventLoopProxy<AppEvent>,
        start_url: Option<Url>,
        pinned: bool,
    },
    Running(Rc<Browser>),
}

impl App {
    /// `pinned` says whether the sidebar starts pinned.
    pub fn new(event_loop: &EventLoop<AppEvent>, start_url: Option<Url>, pinned: bool) -> Self {
        Self::Initial {
            proxy: event_loop.create_proxy(),
            start_url,
            pinned,
        }
    }
}

pub struct Browser {
    window: Window,
    chrome: Chrome,
    servo: Servo,
    rendering_context: Rc<WindowRenderingContext>,
    tabs: RefCell<Vec<WebView>>,
    active: Cell<usize>,
    favicons: RefCell<HashMap<WebViewId, Retained<NSImage>>>,
    /// Page area in physical pixels, relative to the window's content view.
    page_rect: Cell<(PhysicalPosition<f64>, PhysicalSize<u32>)>,
    /// Last cursor position in page coordinates, if the cursor is over the page.
    cursor: Cell<Option<DevicePoint>>,
    modifiers: Cell<ModifiersState>,
    history: RefCell<History>,
    proxy: EventLoopProxy<AppEvent>,
    /// Holds the autofill user script, for every tab.
    user_content: Rc<UserContentManager>,
    passwords: Passwords,
}

impl Browser {
    fn active_tab(&self) -> Option<WebView> {
        self.tabs.borrow().get(self.active.get()).cloned()
    }

    fn is_active(&self, webview: &WebView) -> bool {
        self.active_tab().is_some_and(|active| active.id() == webview.id())
    }

    fn open_tab(self: &Rc<Self>, url: Url) {
        let webview = WebViewBuilder::new(&self.servo, self.rendering_context.clone())
            .url(url)
            .hidpi_scale_factor(Scale::new(self.window.scale_factor() as f32))
            .user_content_manager(self.user_content.clone())
            .delegate(self.clone())
            .build();
        self.add_tab(webview);
    }

    fn add_tab(&self, webview: WebView) {
        let index = {
            let mut tabs = self.tabs.borrow_mut();
            tabs.push(webview);
            tabs.len() - 1
        };
        self.activate(index);
    }

    /// Makes the tab at `index` the visible, focused one.
    fn activate(&self, index: usize) {
        {
            let tabs = self.tabs.borrow();
            let Some(next) = tabs.get(index) else { return };
            if let Some(previous) = tabs.get(self.active.get()) {
                if previous.id() != next.id() {
                    previous.hide();
                    previous.set_focused(false);
                    self.hide_password_offer();
                    self.dismiss_password_prompt();
                }
            }
            next.resize(self.page_rect.get().1);
            next.show();
            next.set_focused(true);
        }
        self.active.set(index);
        self.refresh_chrome();
        self.window.request_redraw();
    }

    /// Closes the tab at `index`. Returns `false` when no tab is left.
    fn close_tab(&self, index: usize) -> bool {
        let remaining = {
            let mut tabs = self.tabs.borrow_mut();
            if index >= tabs.len() {
                return true;
            }
            let closed = tabs.remove(index);
            self.favicons.borrow_mut().remove(&closed.id());
            tabs.len()
        };
        if remaining == 0 {
            return false;
        }
        let active = self.active.get();
        let next = if index < active || active >= remaining { active.saturating_sub(1) } else { active };
        // Force `activate` to show the new tab even if the index is unchanged.
        self.active.set(usize::MAX);
        self.activate(next.min(remaining - 1));
        true
    }

    fn cycle_tabs(&self, backwards: bool) {
        let count = self.tabs.borrow().len();
        if count < 2 {
            return;
        }
        let active = self.active.get();
        self.activate(if backwards { (active + count - 1) % count } else { (active + 1) % count });
    }

    /// Syncs the sidebar, toolbar and window title with the tabs.
    fn refresh_chrome(&self) {
        let active = self.active.get();
        let favicons = self.favicons.borrow();
        let infos: Vec<TabInfo> = self
            .tabs
            .borrow()
            .iter()
            .enumerate()
            .map(|(index, tab)| TabInfo {
                title: tab_title(tab),
                favicon: favicons.get(&tab.id()).cloned(),
                active: index == active,
                loading: tab.load_status() != LoadStatus::Complete,
            })
            .collect();
        drop(favicons);
        self.chrome.set_tabs(infos);

        let Some(tab) = self.active_tab() else { return };
        self.chrome.set_nav_state(&NavState {
            url: tab
                .url()
                .filter(|url| !address::is_new_tab_page(url))
                .map(|url| url.to_string())
                .unwrap_or_default(),
            can_go_back: tab.can_go_back(),
            can_go_forward: tab.can_go_forward(),
        });
        // Hidden in the title bar, but used by Mission Control and the Window menu.
        self.window.set_title(&format!("{} — {APP_NAME}", tab_title(&tab)));
    }

    fn layout(&self) {
        let scale = self.window.scale_factor();
        let size: LogicalSize<f64> = self.window.inner_size().to_logical(scale);
        let page = self.chrome.layout(size.width, size.height);
        self.page_rect.set(physical_rect(page, scale));
        // The field it points at moved.
        self.hide_password_offer();
    }

    fn send_input(&self, event: InputEvent) {
        if let Some(tab) = self.active_tab() {
            tab.notify_input_event(event);
        }
    }

    /// Converts a window position into page coordinates if it lies over the page and is
    /// not covered by the floating sidebar or the top strip.
    fn page_point(&self, position: PhysicalPosition<f64>) -> Option<DevicePoint> {
        let scale = self.window.scale_factor();
        if self.chrome.covers_point(position.x / scale, position.y / scale) {
            return None;
        }
        let (origin, size) = self.page_rect.get();
        let x = position.x - origin.x;
        let y = position.y - origin.y;
        let inside = x >= 0.0 && y >= 0.0 && x < size.width as f64 && y < size.height as f64;
        inside.then(|| DevicePoint::new(x as f32, y as f32))
    }

    /// The pointer moved to `position` (physical pixels of the content view).
    fn cursor_moved(&self, position: PhysicalPosition<f64>) {
        let scale = self.window.scale_factor();
        self.chrome.pointer_moved(position.x / scale, position.y / scale);
        let point = self.page_point(position);
        let was_inside = self.cursor.replace(point).is_some();
        match point {
            Some(point) => self.send_input(InputEvent::MouseMove(MouseMoveEvent::new(point.into()))),
            None if was_inside => {
                self.window.set_cursor(winit::window::CursorIcon::Default);
                self.send_input(InputEvent::MouseLeftViewport(MouseLeftViewportEvent {
                    focus_moving_to_another_iframe: false,
                }));
            },
            None => {},
        }
    }

    /// The pointer left the window (the chrome is told separately).
    fn cursor_left(&self) {
        if self.cursor.take().is_some() {
            self.send_input(InputEvent::MouseLeftViewport(MouseLeftViewportEvent {
                focus_moving_to_another_iframe: false,
            }));
        }
    }

    /// Answers a command from the debug socket; see [`debug::HELP`].
    fn handle_debug(self: &Rc<Self>, request: debug::Request, event_loop: &ActiveEventLoop) {
        let reply = request.reply;
        let command = match debug::parse(&request.line) {
            Ok(command) => command,
            Err(error) => return reply.error(error),
        };
        let scale = self.window.scale_factor();
        let physical = |x: f64, y: f64| PhysicalPosition::new(x * scale, y * scale);
        match command {
            Command::Help => return reply.ok(json!({ "help": debug::HELP })),
            Command::State => {},
            Command::Pointer { x, y } => self.cursor_moved(physical(x, y)),
            Command::Leave { left, top } => {
                self.chrome.pointer_left_past(left, top);
                self.cursor_left();
            },
            Command::Click { x, y } => {
                self.cursor_moved(physical(x, y));
                let Some(point) = self.cursor.get() else {
                    return reply.error(format!("{x}, {y} is not on the page"));
                };
                self.chrome.focus_page();
                let button = winit::event::MouseButton::Left;
                self.send_input(input::mouse_button(ElementState::Pressed, button, point));
                self.send_input(input::mouse_button(ElementState::Released, button, point));
            },
            Command::Toggle => self.handle_ui(UiCommand::ToggleSidebar, event_loop),
            Command::FocusAddress => self.chrome.focus_address(),
            Command::Type(text) => {
                // Answered with the suggestions, not before they arrive.
                if let Some(command) = self.chrome.type_address(&text) {
                    self.handle_ui(command, event_loop);
                }
            },
            Command::Key(key) => match self.chrome.press_address_key(&key) {
                Ok(Some(command)) => self.handle_ui(command, event_loop),
                Ok(None) => {},
                Err(error) => return reply.error(error),
            },
            Command::Unfocus => self.chrome.focus_page(),
            Command::Open(text) => self.handle_ui(UiCommand::Navigate(text), event_loop),
            Command::Back => self.handle_ui(UiCommand::Back, event_loop),
            Command::Forward => self.handle_ui(UiCommand::Forward, event_loop),
            Command::Reload => self.handle_ui(UiCommand::Reload, event_loop),
            Command::NewTab => self.handle_ui(UiCommand::NewTab, event_loop),
            Command::Select(index) => self.handle_ui(UiCommand::SelectTab(index), event_loop),
            Command::Close(index) => self.handle_ui(UiCommand::CloseTab(index), event_loop),
            Command::Resize { width, height } => {
                let _ = self.window.request_inner_size(LogicalSize::new(width, height));
            },
            Command::Js(script) => {
                let Some(tab) = self.active_tab() else { return reply.error("no tab") };
                tab.evaluate_javascript(script, move |result| match result {
                    Ok(value) => reply.ok(json!({ "result": value })),
                    Err(error) => reply.error(format!("{error:?}")),
                });
                return;
            },
            Command::Passwords => return reply.ok(self.passwords_debug_state()),
            Command::PasswordAdd { url, username, password } => {
                if let Err(error) = self.add_test_password(&url, &username, &password) {
                    return reply.error(error);
                }
                return reply.ok(self.passwords_debug_state());
            },
            Command::PasswordImport(path) => match self.import_test_passwords(&path) {
                Ok((saved, skipped)) => return reply.ok(json!({ "saved": saved, "skipped": skipped })),
                Err(error) => return reply.error(error),
            },
            Command::PasswordPick(index) => {
                if self.chrome.passwords().offered(index).is_none() {
                    return reply.error(format!("no login {index} offered"));
                }
                self.handle_password_action(PasswordAction::Fill(index));
                return reply.ok(self.passwords_debug_state());
            },
            Command::PasswordPrompt(answer) => {
                let action = match answer.as_str() {
                    "save" => PasswordAction::Save,
                    "not-now" => PasswordAction::NotNow,
                    "never" => PasswordAction::Never,
                    _ => return reply.error("password-prompt save|not-now|never"),
                };
                self.handle_password_action(action);
                return reply.ok(self.passwords_debug_state());
            },
            Command::Screenshot(path) => {
                let Some(tab) = self.active_tab() else { return reply.error("no tab") };
                tab.take_screenshot(None, move |result| match result {
                    Ok(image) => match image.save(&path) {
                        Ok(()) => reply.ok(json!({
                            "saved": path,
                            "width": image.width(),
                            "height": image.height(),
                        })),
                        Err(error) => reply.error(error),
                    },
                    Err(error) => reply.error(format!("{error:?}")),
                });
                return;
            },
        }
        reply.ok(self.debug_state());
    }

    /// Everything the debug socket's `state` command reports.
    fn debug_state(&self) -> serde_json::Value {
        let scale = self.window.scale_factor();
        let size: LogicalSize<f64> = self.window.inner_size().to_logical(scale);
        let active = self.active.get();
        let tabs: Vec<_> = self
            .tabs
            .borrow()
            .iter()
            .enumerate()
            .map(|(index, tab)| {
                json!({
                    "title": tab_title(tab),
                    "url": tab.url().map(|url| url.to_string()),
                    "loading": tab.load_status() != LoadStatus::Complete,
                    "active": index == active,
                })
            })
            .collect();
        json!({
            "ui": self.chrome.state(),
            "layout": self.chrome.current_layout(),
            "address": self.chrome.address_state(),
            "history_size": self.history.borrow().len(),
            "passwords": self.chrome.passwords().debug_state(),
            "cursor_on_page": self.cursor.get().map(|point| [point.x, point.y]),
            "window": {
                "width": size.width,
                "height": size.height,
                "scale": scale,
                "number": self.chrome.window_number(),
            },
            "tabs": tabs,
        })
    }

    fn handle_ui(self: &Rc<Self>, command: UiCommand, event_loop: &ActiveEventLoop) {
        let tab = self.active_tab();
        match command {
            UiCommand::Navigate(text) => {
                if let Some(tab) = tab {
                    tab.load(address::resolve(&text));
                    self.chrome.focus_page();
                }
            },
            UiCommand::Back => {
                if let Some(tab) = tab.filter(|tab| tab.can_go_back()) {
                    tab.go_back(1);
                }
            },
            UiCommand::Forward => {
                if let Some(tab) = tab.filter(|tab| tab.can_go_forward()) {
                    tab.go_forward(1);
                }
            },
            UiCommand::Reload => {
                if let Some(tab) = tab {
                    tab.reload();
                }
            },
            UiCommand::NewTab => self.new_tab(),
            UiCommand::SelectTab(index) => self.activate(index),
            UiCommand::CloseTab(index) => {
                if !self.close_tab(index) {
                    event_loop.exit();
                }
            },
            UiCommand::ToggleSidebar => {
                // The page keeps its old size while the card animates, then re-renders.
                let page = self.chrome.toggle_sidebar();
                self.page_rect.set(physical_rect(page, self.window.scale_factor()));
            },
            UiCommand::SidebarAnimationDone => {
                if let Some(tab) = tab {
                    tab.resize(self.page_rect.get().1);
                }
                self.window.request_redraw();
            },
            UiCommand::FocusAddress => self.chrome.focus_address(),
            UiCommand::AddressEdited { text, complete } => {
                let history = self.history.borrow();
                let now = history::now();
                let completion = complete.then(|| history.inline_completion(&text, now)).flatten();
                let mut items = history.suggest(&text, now, MAX_SUGGESTIONS);
                // The page the field completes to comes first, like Safari's top hit.
                if let Some(completion) = &completion {
                    let completion = completion.to_lowercase();
                    if let Some(index) =
                        items.iter().position(|item| item.display_url.to_lowercase().starts_with(&completion))
                    {
                        items[..=index].rotate_right(1);
                    }
                }
                self.chrome.show_suggestions(&text, completion, items);
            },
            UiCommand::AddressCancelled => {
                self.chrome.focus_page();
                self.refresh_chrome();
            },
            UiCommand::CloseActiveTab => {
                if !self.close_tab(self.active.get()) {
                    event_loop.exit();
                }
            },
            UiCommand::Password(action) => self.handle_password_action(action),
            UiCommand::ImportPasswords => self.choose_password_import(),
            UiCommand::ImportPasswordsFrom(path) => self.import_passwords_and_report(&path),
        }
    }

    fn save_history(&self) {
        if let Err(error) = self.history.borrow().save() {
            eprintln!("Could not save the history: {error}");
        }
    }

    fn new_tab(self: &Rc<Self>) {
        self.open_tab(address::new_tab_url());
        self.chrome.focus_address();
    }

    /// Handles browser shortcuts (⌘). Returns `true` when the key was consumed.
    fn handle_shortcut(self: &Rc<Self>, event: &KeyEvent, event_loop: &ActiveEventLoop) -> bool {
        let modifiers = self.modifiers.get();

        if modifiers.control_key() && event.logical_key == Key::Named(NamedKey::Tab) {
            if event.state == ElementState::Pressed {
                self.cycle_tabs(modifiers.shift_key());
            }
            return true;
        }

        if !modifiers.super_key() {
            return false;
        }
        let Key::Character(text) = &event.logical_key else {
            return false;
        };
        let command = match text.to_lowercase().as_str() {
            "l" if modifiers.shift_key() => UiCommand::ToggleSidebar,
            "l" => {
                if event.state == ElementState::Pressed {
                    self.chrome.focus_address();
                }
                return true;
            },
            "t" => UiCommand::NewTab,
            "w" => UiCommand::CloseTab(self.active.get()),
            "r" => UiCommand::Reload,
            "[" => UiCommand::Back,
            "]" => UiCommand::Forward,
            "q" => {
                event_loop.exit();
                return true;
            },
            "=" | "+" | "-" | "0" => {
                if let (Some(tab), ElementState::Pressed) = (self.active_tab(), event.state) {
                    let zoom = match text.as_str() {
                        "-" => tab.page_zoom() / ZOOM_STEP,
                        "0" => 1.0,
                        _ => tab.page_zoom() * ZOOM_STEP,
                    };
                    tab.set_page_zoom(zoom);
                }
                return true;
            },
            // Everything else (⌘C, ⌘V, ⌘A, …) goes to the page.
            _ => return false,
        };
        if event.state == ElementState::Pressed {
            self.handle_ui(command, event_loop);
        }
        true
    }
}

impl WebViewDelegate for Browser {
    fn notify_new_frame_ready(&self, _webview: WebView) {
        self.window.request_redraw();
    }

    fn notify_page_title_changed(&self, webview: WebView, title: Option<String>) {
        if let (Some(url), Some(title)) = (webview.url(), title) {
            if self.history.borrow_mut().set_title(&url, &title) {
                self.save_history();
            }
        }
        self.refresh_chrome();
    }

    fn notify_url_changed(&self, webview: WebView, url: Url) {
        if self.is_active(&webview) {
            self.hide_password_offer();
        }
        if self.history.borrow_mut().record_visit(&url, history::now()) {
            self.save_history();
        }
        self.refresh_chrome();
    }

    fn notify_load_status_changed(&self, _webview: WebView, _status: LoadStatus) {
        self.refresh_chrome();
    }

    fn notify_favicon_changed(&self, webview: WebView) {
        let image = webview.favicon().and_then(|favicon| chrome::favicon_image(&favicon));
        match image {
            Some(image) => self.favicons.borrow_mut().insert(webview.id(), image),
            None => self.favicons.borrow_mut().remove(&webview.id()),
        };
        self.refresh_chrome();
    }

    fn notify_history_changed(&self, _webview: WebView, _entries: Vec<Url>, _current: usize) {
        self.refresh_chrome();
    }

    fn notify_cursor_changed(&self, webview: WebView, cursor: Cursor) {
        if !self.is_active(&webview) || self.cursor.get().is_none() {
            return;
        }
        match input::cursor_icon(cursor) {
            Some(icon) => {
                self.window.set_cursor_visible(true);
                self.window.set_cursor(icon);
            },
            None => self.window.set_cursor_visible(false),
        }
    }

    fn request_create_new(&self, parent: WebView, request: CreateNewWebViewRequest) {
        // window.open() and target="_blank" links open as a new tab.
        let webview = request
            .builder(self.rendering_context.clone())
            .hidpi_scale_factor(Scale::new(self.window.scale_factor() as f32))
            .user_content_manager(self.user_content.clone())
            .delegate(parent.delegate())
            .build();
        self.add_tab(webview);
    }

    fn notify_closed(&self, webview: WebView) {
        // window.close() from the page.
        let index = self.tabs.borrow().iter().position(|tab| tab.id() == webview.id());
        if let Some(index) = index {
            self.close_tab(index);
        }
    }

    fn show_console_message(&self, webview: WebView, level: ConsoleLogLevel, message: String) {
        // Messages of the autofill script carry passwords: handled, never logged.
        match autofill::parse_message(&message) {
            Some(Ok(message)) => return self.handle_page_message(&webview, message),
            Some(Err(error)) => return eprintln!("Malformed autofill message: {error}"),
            None => {},
        }
        // Page console output goes to the terminal, for debugging sites.
        let host = webview
            .url()
            .and_then(|url| url.host_str().map(str::to_owned))
            .unwrap_or_default();
        eprintln!("[console {level:?}] {host}: {message}");
    }

    fn notify_crashed(&self, webview: WebView, reason: String, _backtrace: Option<String>) {
        eprintln!("Tab {:?} crashed: {reason}", webview.id());
    }
}

impl ApplicationHandler<AppEvent> for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        let Self::Initial { proxy, start_url, pinned } = self else {
            return;
        };

        let window = event_loop
            .create_window(
                Window::default_attributes()
                    .with_title(APP_NAME)
                    .with_inner_size(LogicalSize::new(1320.0, 840.0))
                    .with_min_inner_size(LogicalSize::new(640.0, 420.0))
                    .with_titlebar_transparent(true)
                    .with_title_hidden(true)
                    .with_fullsize_content_view(true),
            )
            .expect("Failed to create window");

        let RawWindowHandle::AppKit(handle) =
            window.window_handle().expect("window handle").as_raw()
        else {
            unreachable!("macOS windows have AppKit handles");
        };
        let chrome = Chrome::new(handle.ns_view, proxy.clone(), *pinned);
        chrome.install_menus();

        let scale = window.scale_factor();
        let size: LogicalSize<f64> = window.inner_size().to_logical(scale);
        let page = physical_rect(chrome.layout(size.width, size.height), scale);

        let display_handle = event_loop.display_handle().expect("display handle");
        let rendering_context = Rc::new(
            WindowRenderingContext::new(display_handle, chrome.page_window_handle(), page.1)
                .expect("Could not create RenderingContext for the page view"),
        );
        let _ = rendering_context.make_current();

        let servo = ServoBuilder::default()
            .preferences(preferences())
            .event_loop_waker(Box::new(Waker(proxy.clone())))
            .build();
        servo.setup_logging();
        let servo_handle = servo.clone();

        let browser = Rc::new(Browser {
            window,
            chrome,
            servo,
            rendering_context,
            tabs: Default::default(),
            active: Cell::new(0),
            favicons: Default::default(),
            page_rect: Cell::new(page),
            cursor: Cell::new(None),
            modifiers: Cell::new(ModifiersState::empty()),
            history: RefCell::new(load_history()),
            proxy: proxy.clone(),
            user_content: password_flow::user_content(&servo_handle),
            passwords: Passwords::from_env(),
        });
        match start_url.take() {
            Some(url) => browser.open_tab(url),
            None => browser.new_tab(),
        }
        *self = Self::Running(browser);
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: AppEvent) {
        let Self::Running(browser) = self else {
            return;
        };
        match event {
            AppEvent::Wake => browser.servo.spin_event_loop(),
            AppEvent::Ui(command) => browser.handle_ui(command, event_loop),
            AppEvent::Debug(request) => browser.handle_debug(request, event_loop),
            AppEvent::PasswordAuthenticated { tab, account, result } => browser.fill_password(tab, account, result),
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        let Self::Running(browser) = self else {
            return;
        };
        browser.servo.spin_event_loop();

        match event {
            WindowEvent::CloseRequested => event_loop.exit(),
            WindowEvent::RedrawRequested => {
                if let Some(tab) = browser.active_tab() {
                    tab.paint();
                    browser.rendering_context.present();
                }
            },
            WindowEvent::Resized(_) => {
                browser.layout();
                // Resizes the shared rendering context, and with it every tab.
                if let Some(tab) = browser.active_tab() {
                    tab.resize(browser.page_rect.get().1);
                }
                browser.window.request_redraw();
            },
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                for tab in browser.tabs.borrow().iter() {
                    tab.set_hidpi_scale_factor(Scale::new(scale_factor as f32));
                }
                browser.layout();
            },
            WindowEvent::ModifiersChanged(modifiers) => {
                browser.modifiers.set(modifiers.state());
            },
            WindowEvent::KeyboardInput { event, .. } => {
                if !browser.handle_shortcut(&event, event_loop) {
                    browser.send_input(input::keyboard(&event, browser.modifiers.get()));
                }
            },
            WindowEvent::CursorMoved { position, .. } => browser.cursor_moved(position),
            WindowEvent::CursorLeft { .. } => {
                browser.chrome.pointer_left();
                browser.cursor_left();
            },
            WindowEvent::MouseInput { state, button, .. } => {
                if let Some(point) = browser.cursor.get() {
                    if state == ElementState::Pressed {
                        // Clicking the page takes focus from the address field.
                        browser.chrome.focus_page();
                    }
                    browser.send_input(input::mouse_button(state, button, point));
                }
            },
            WindowEvent::MouseWheel { delta, .. } => {
                if let Some(point) = browser.cursor.get() {
                    browser.send_input(input::wheel(delta, point));
                }
            },
            _ => {},
        }
    }
}

/// Servo preferences. Some web APIs that common sites rely on are still marked
/// experimental in Servo and off by default; without them those sites fail with
/// JavaScript errors (about.gitlab.com, for example, needs IntersectionObserver).
fn preferences() -> Preferences {
    Preferences {
        dom_intersection_observer_enabled: true,
        dom_resize_observer_enabled: true,
        dom_indexeddb_enabled: true,
        dom_web_animations_enabled: true,
        dom_webgl2_enabled: true,
        layout_css_columns_enabled: true,
        ..Preferences::default()
    }
}

/// The history file is `BROWSER_HISTORY` if set, else the one in Application Support.
fn load_history() -> History {
    let path = std::env::var_os("BROWSER_HISTORY")
        .filter(|path| !path.is_empty())
        .map(Into::into)
        .or_else(History::default_path);
    match path {
        Some(path) => History::load(path),
        None => History::default(),
    }
}

fn tab_title(tab: &WebView) -> String {
    tab.page_title()
        .filter(|title| !title.trim().is_empty())
        .or_else(|| {
            tab.url()
                .filter(|url| !address::is_new_tab_page(url))
                .map(|url| url.host_str().unwrap_or(url.as_str()).to_owned())
        })
        .unwrap_or_else(|| "Nový panel".to_owned())
}

fn physical_rect(rect: NSRect, scale: f64) -> (PhysicalPosition<f64>, PhysicalSize<u32>) {
    (
        PhysicalPosition::new(rect.origin.x * scale, rect.origin.y * scale),
        PhysicalSize::new(
            (rect.size.width * scale).round() as u32,
            (rect.size.height * scale).round() as u32,
        ),
    )
}
