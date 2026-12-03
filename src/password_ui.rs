/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Native password UI over the page: the glass list of saved logins under a focused
//! login field, and the "save this password?" prompt. Clicks become
//! [`UiCommand::Password`]; the app does the work.

use std::cell::RefCell;

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject, NSObjectProtocol};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSBezelStyle, NSButton, NSColor, NSFont, NSFontWeightMedium, NSFontWeightSemibold, NSGlassEffectView,
    NSImageView, NSLineBreakMode, NSTextField, NSView,
};
use objc2_foundation::{NSRect, NSString};
use serde_json::json;
use winit::event_loop::EventLoopProxy;

use crate::app::{AppEvent, UiCommand};
use crate::chrome::{FlippedView, rect, symbol};
use crate::passwords::Account;

const ROW_HEIGHT: f64 = 40.0;
const PADDING: f64 = 5.0;
const OFFER_MIN_WIDTH: f64 = 260.0;
const OFFER_MAX_WIDTH: f64 = 380.0;
const PROMPT_WIDTH: f64 = 400.0;
const PROMPT_HEIGHT: f64 = 104.0;
/// The prompt sits below the top strip, at the right edge of the window.
const PROMPT_TOP: f64 = 60.0;
const PROMPT_MARGIN: f64 = 14.0;

/// What a click in the password UI asks for.
#[derive(Debug)]
pub enum PasswordAction {
    /// Fill the login at this index of the offer.
    Fill(usize),
    Save,
    NotNow,
    Never,
}

/// The prompt's question.
pub struct PromptText {
    pub update: bool,
    pub username: String,
    pub host: String,
}

pub struct PasswordUi {
    target: Retained<PasswordTarget>,
    offer: Retained<NSGlassEffectView>,
    offer_list: Retained<FlippedView>,
    offer_rows: RefCell<Vec<Retained<NSView>>>,
    offered: RefCell<Vec<Account>>,
    prompt: Retained<NSGlassEffectView>,
    prompt_content: Retained<FlippedView>,
    prompt_title: Retained<NSTextField>,
    prompt_detail: Retained<NSTextField>,
    save: Retained<NSButton>,
    never: Retained<NSButton>,
    not_now: Retained<NSButton>,
}

impl PasswordUi {
    /// Creates the (hidden) views as subviews of `root`, above everything added before.
    pub fn new(mtm: MainThreadMarker, root: &NSView, proxy: EventLoopProxy<AppEvent>) -> Self {
        let target = PasswordTarget::new(mtm, proxy);

        let offer = NSGlassEffectView::new(mtm);
        offer.setCornerRadius(14.0);
        let offer_list = FlippedView::new(mtm);
        offer.setContentView(Some(&offer_list));
        offer.setHidden(true);
        root.addSubview(&offer);

        let prompt = NSGlassEffectView::new(mtm);
        prompt.setCornerRadius(20.0);
        let prompt_content = FlippedView::new(mtm);
        prompt.setContentView(Some(&prompt_content));
        prompt.setHidden(true);
        root.addSubview(&prompt);

        let icon = NSImageView::imageViewWithImage(&symbol("key.fill", "Heslo", 20.0).expect("SF Symbol"), mtm);
        icon.setContentTintColor(Some(&NSColor::controlAccentColor()));
        icon.setFrame(rect(16.0, 16.0, 28.0, 28.0));
        prompt_content.addSubview(&icon);

        let label = |font: Retained<NSFont>, color: Retained<NSColor>, frame: NSRect| {
            let field = NSTextField::labelWithString(&NSString::from_str(""), mtm);
            field.setFont(Some(&font));
            field.setTextColor(Some(&color));
            field.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
            field.setFrame(frame);
            prompt_content.addSubview(&field);
            field
        };
        let text_width = PROMPT_WIDTH - 56.0 - 16.0;
        let prompt_title = label(
            NSFont::systemFontOfSize_weight(13.0, unsafe { NSFontWeightSemibold }),
            NSColor::labelColor(),
            rect(56.0, 14.0, text_width, 18.0),
        );
        let prompt_detail = label(
            NSFont::systemFontOfSize(12.0),
            NSColor::secondaryLabelColor(),
            rect(56.0, 33.0, text_width, 16.0),
        );

        let button = |title: &str, action, prominent: bool| {
            let button = unsafe {
                NSButton::buttonWithTitle_target_action(&NSString::from_str(title), Some(&target), Some(action), mtm)
            };
            button.setBezelStyle(NSBezelStyle::Glass);
            if prominent {
                button.setBezelColor(Some(&NSColor::controlAccentColor()));
            }
            prompt_content.addSubview(&button);
            button
        };
        let never = button("Nikdy pro tento web", sel!(neverSave:), false);
        let not_now = button("Teď ne", sel!(notNow:), false);
        let save = button("Uložit", sel!(savePassword:), true);

        Self {
            target,
            offer,
            offer_list,
            offer_rows: RefCell::default(),
            offered: RefCell::default(),
            prompt,
            prompt_content,
            prompt_title,
            prompt_detail,
            save,
            never,
            not_now,
        }
    }

    /// Shows `accounts` under the login field at `field` (window points), or above it
    /// when there is no room below, in a window `width` × `height`.
    pub fn show_offer(&self, accounts: Vec<Account>, field: NSRect, width: f64, height: f64) {
        if accounts.is_empty() {
            return self.hide_offer();
        }
        let mtm = MainThreadMarker::from(&*self.target);
        let list_width = field.size.width.clamp(OFFER_MIN_WIDTH, OFFER_MAX_WIDTH).min(width - 16.0);
        let list_height = accounts.len() as f64 * ROW_HEIGHT + 2.0 * PADDING;
        for row in self.offer_rows.borrow_mut().drain(..) {
            row.removeFromSuperview();
        }
        let rows: Vec<_> = accounts
            .iter()
            .enumerate()
            .map(|(index, account)| account_row(mtm, &self.target, index, account, list_width - 2.0 * PADDING))
            .collect();
        for (index, row) in rows.iter().enumerate() {
            row.setFrame(rect(PADDING, PADDING + index as f64 * ROW_HEIGHT, list_width - 2.0 * PADDING, ROW_HEIGHT));
            self.offer_list.addSubview(row);
        }
        self.offer_rows.replace(rows);
        self.offered.replace(accounts);

        let x = field.origin.x.clamp(8.0, (width - list_width - 8.0).max(8.0));
        let below = field.origin.y + field.size.height + 4.0;
        let y = if below + list_height <= height - 8.0 {
            below
        } else {
            (field.origin.y - list_height - 4.0).max(8.0)
        };
        self.offer.setFrame(rect(x, y, list_width, list_height));
        self.offer_list.setFrame(rect(0.0, 0.0, list_width, list_height));
        self.offer.setHidden(false);
    }

    pub fn hide_offer(&self) {
        self.offer.setHidden(true);
        self.offered.replace(Vec::new());
    }

    /// The account at `index` of the visible offer.
    pub fn offered(&self, index: usize) -> Option<Account> {
        if self.offer.isHidden() {
            return None;
        }
        self.offered.borrow().get(index).cloned()
    }

    /// Asks whether to save (or update) a password, at the top right of a window
    /// `width` wide.
    pub fn show_prompt(&self, text: &PromptText, width: f64) {
        let title = if text.update { "Aktualizovat uložené heslo?" } else { "Uložit heslo?" };
        let username = if text.username.is_empty() { "bez uživatelského jména".to_owned() } else { format!("„{}“", text.username) };
        self.prompt_title.setStringValue(&NSString::from_str(title));
        self.prompt_detail.setStringValue(&NSString::from_str(&format!("{username} na {}", text.host)));
        self.save.setTitle(&NSString::from_str(if text.update { "Aktualizovat" } else { "Uložit" }));
        // "Never" makes no sense for a site that already has this login saved.
        self.never.setHidden(text.update);

        // Buttons right-aligned in one row.
        let mut right = PROMPT_WIDTH - 14.0;
        for button in [&self.save, &self.not_now, &self.never] {
            if button.isHidden() {
                continue;
            }
            button.sizeToFit();
            let size = button.frame().size;
            right -= size.width;
            button.setFrame(rect(right, PROMPT_HEIGHT - 14.0 - size.height, size.width, size.height));
            right -= 8.0;
        }
        self.place_prompt(width);
        self.prompt.setHidden(false);
    }

    pub fn place_prompt(&self, width: f64) {
        let x = (width - PROMPT_WIDTH - PROMPT_MARGIN).max(8.0);
        self.prompt.setFrame(rect(x, PROMPT_TOP, PROMPT_WIDTH, PROMPT_HEIGHT));
        self.prompt_content.setFrame(rect(0.0, 0.0, PROMPT_WIDTH, PROMPT_HEIGHT));
    }

    pub fn hide_prompt(&self) {
        self.prompt.setHidden(true);
    }

    /// Whether a point of the content view lies on the visible offer or prompt.
    pub fn covers(&self, x: f64, y: f64) -> bool {
        [&self.offer, &self.prompt].into_iter().any(|view| {
            let frame = view.frame();
            !view.isHidden()
                && x >= frame.origin.x
                && y >= frame.origin.y
                && x < frame.origin.x + frame.size.width
                && y < frame.origin.y + frame.size.height
        })
    }

    /// For the debug socket: what is shown, without any password.
    pub fn debug_state(&self) -> serde_json::Value {
        let frame = |view: &NSGlassEffectView| {
            let frame = view.frame();
            (!view.isHidden()).then(|| [frame.origin.x, frame.origin.y, frame.size.width, frame.size.height])
        };
        json!({
            "offer": frame(&self.offer),
            "offered": *self.offered.borrow(),
            "prompt": frame(&self.prompt).map(|frame| json!({
                "frame": frame,
                "title": self.prompt_title.stringValue().to_string(),
                "detail": self.prompt_detail.stringValue().to_string(),
            })),
        })
    }
}

/// One login in the offer: key icon, username and site, with a transparent button
/// over it for clicks.
fn account_row(
    mtm: MainThreadMarker,
    target: &PasswordTarget,
    index: usize,
    account: &Account,
    width: f64,
) -> Retained<NSView> {
    let row = FlippedView::new(mtm);
    row.setWantsLayer(true);
    if let Some(layer) = row.layer() {
        layer.setCornerRadius(9.0);
    }
    let icon = NSImageView::imageViewWithImage(&symbol("key.fill", "Heslo", 13.0).expect("SF Symbol"), mtm);
    icon.setContentTintColor(Some(&NSColor::secondaryLabelColor()));
    icon.setFrame(rect(10.0, (ROW_HEIGHT - 18.0) / 2.0, 18.0, 18.0));
    row.addSubview(&icon);

    let label = |text: &str, font: Retained<NSFont>, color: Retained<NSColor>, y: f64, height: f64| {
        let field = NSTextField::labelWithString(&NSString::from_str(text), mtm);
        field.setFont(Some(&font));
        field.setTextColor(Some(&color));
        field.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
        field.setFrame(rect(36.0, y, width - 46.0, height));
        row.addSubview(&field);
    };
    let username = if account.username.is_empty() { "(bez uživatelského jména)" } else { &account.username };
    label(username, NSFont::systemFontOfSize_weight(13.0, unsafe { NSFontWeightMedium }), NSColor::labelColor(), 4.0, 17.0);
    label(&account.host(), NSFont::systemFontOfSize(11.0), NSColor::secondaryLabelColor(), 21.0, 14.0);

    let button = unsafe {
        NSButton::buttonWithTitle_target_action(&NSString::from_str(""), Some(target), Some(sel!(fillAccount:)), mtm)
    };
    button.setBordered(false);
    button.setTransparent(true);
    button.setTag(index as isize);
    button.setToolTip(Some(&NSString::from_str("Vyplnit (Touch ID)")));
    button.setFrame(rect(0.0, 0.0, width, ROW_HEIGHT));
    row.addSubview(&button);
    Retained::into_super(row)
}

define_class!(
    /// Target of the password UI's buttons.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "ServoBrowserPasswordTarget"]
    #[ivars = EventLoopProxy<AppEvent>]
    pub struct PasswordTarget;

    unsafe impl NSObjectProtocol for PasswordTarget {}

    impl PasswordTarget {
        #[unsafe(method(fillAccount:))]
        fn fill_account(&self, sender: &AnyObject) {
            let tag: isize = unsafe { msg_send![sender, tag] };
            self.send(PasswordAction::Fill(tag as usize));
        }

        #[unsafe(method(savePassword:))]
        fn save_password(&self, _sender: &AnyObject) {
            self.send(PasswordAction::Save);
        }

        #[unsafe(method(notNow:))]
        fn not_now(&self, _sender: &AnyObject) {
            self.send(PasswordAction::NotNow);
        }

        #[unsafe(method(neverSave:))]
        fn never_save(&self, _sender: &AnyObject) {
            self.send(PasswordAction::Never);
        }
    }
);

impl PasswordTarget {
    fn new(mtm: MainThreadMarker, proxy: EventLoopProxy<AppEvent>) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(proxy);
        unsafe { msg_send![super(this), init] }
    }

    fn send(&self, action: PasswordAction) {
        let _ = self.ivars().send_event(AppEvent::Ui(UiCommand::Password(action)));
    }
}
