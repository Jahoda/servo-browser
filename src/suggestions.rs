/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Address bar suggestions: inline completion in the field and a glass list of visited
//! pages below it. The field's delegate reports typing to the app, which answers with
//! suggestions from the history ([`crate::history`]); arrow keys, Enter and Esc are
//! handled here.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject, NSObjectProtocol, Sel};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSButton, NSColor, NSControl, NSControlTextEditingDelegate, NSFont, NSFontWeightMedium,
    NSGlassEffectView, NSImageView, NSLineBreakMode, NSTextField, NSTextFieldDelegate, NSTextView,
    NSView,
};
use objc2_foundation::{NSNotification, NSRange, NSRect, NSString};
use serde_json::json;
use winit::event_loop::EventLoopProxy;

use crate::app::{AppEvent, UiCommand};
use crate::chrome::{AddressField, FlippedView, rect, symbol};
use crate::history::Suggestion;

/// Most suggestions shown at once.
pub const MAX_SUGGESTIONS: usize = 6;
const ROW_HEIGHT: f64 = 44.0;
const PADDING: f64 = 6.0;
/// The list is at least this wide, also under the narrow address field in the sidebar.
const MIN_WIDTH: f64 = 440.0;
const GAP: f64 = 6.0;

pub struct SuggestionList {
    field: Retained<AddressField>,
    panel: Retained<NSGlassEffectView>,
    list: Retained<FlippedView>,
    proxy: EventLoopProxy<AppEvent>,
    items: RefCell<Vec<Suggestion>>,
    rows: RefCell<Vec<Retained<NSView>>>,
    selected: Cell<Option<usize>>,
    /// What the user typed, before inline completion or a selected suggestion.
    typed: RefCell<String>,
    /// The last edit deleted text, so it must not be completed again.
    deleting: Cell<bool>,
    /// While set, requests for suggestions are kept here instead of being sent; see
    /// [`Self::capture`].
    captured: RefCell<Option<Option<UiCommand>>>,
    /// Address field frame and window width the list is placed against.
    anchor: Cell<(NSRect, f64)>,
}

impl SuggestionList {
    /// Creates the (hidden) list as a subview of `root`, above everything added before.
    pub fn new(
        mtm: MainThreadMarker,
        root: &NSView,
        field: Retained<AddressField>,
        proxy: EventLoopProxy<AppEvent>,
    ) -> Rc<Self> {
        let panel = NSGlassEffectView::new(mtm);
        panel.setCornerRadius(16.0);
        let list = FlippedView::new(mtm);
        panel.setContentView(Some(&list));
        panel.setHidden(true);
        root.addSubview(&panel);
        Rc::new(Self {
            field,
            panel,
            list,
            proxy,
            items: RefCell::default(),
            rows: RefCell::default(),
            selected: Cell::new(None),
            typed: RefCell::default(),
            deleting: Cell::new(false),
            captured: RefCell::new(None),
            anchor: Cell::new((rect(0.0, 0.0, 0.0, 0.0), 0.0)),
        })
    }

    fn send(&self, command: UiCommand) {
        let _ = self.proxy.send_event(AppEvent::Ui(command));
    }

    /// Runs `edit` and returns the suggestion request its text change made, instead of
    /// sending it, so that the debug socket can answer with the suggestions.
    pub fn capture(&self, edit: impl FnOnce()) -> Option<UiCommand> {
        self.captured.replace(Some(None));
        edit();
        self.captured.take().flatten()
    }

    /// Sends a request for suggestions, or keeps it during [`Self::capture`].
    fn request(&self, command: UiCommand) {
        match &mut *self.captured.borrow_mut() {
            Some(slot) => *slot = Some(command),
            None => self.send(command),
        }
    }

    pub fn is_visible(&self) -> bool {
        !self.panel.isHidden()
    }

    fn editing(&self) -> bool {
        self.field.currentEditor().is_some()
    }

    /// The text in the field changed by typing. Returns the [`UiCommand::AddressEdited`]
    /// that asks the app for suggestions, if any are wanted.
    pub fn text_changed(&self) -> Option<UiCommand> {
        let text = self.field.stringValue().to_string();
        // Deleting (also the selected completion) must not complete the text again.
        let deleting = self.deleting.replace(false);
        self.typed.replace(text.clone());
        self.selected.set(None);
        if text.trim().is_empty() {
            self.hide();
            return None;
        }
        Some(UiCommand::AddressEdited { text, complete: !deleting })
    }

    /// Shows the app's answer to [`UiCommand::AddressEdited`] for `typed`.
    pub fn show(
        &self,
        target: &AddressDelegate,
        typed: &str,
        completion: Option<String>,
        items: Vec<Suggestion>,
    ) {
        // The user may have typed on meanwhile.
        if !self.editing() || self.field.stringValue().to_string() != typed {
            return;
        }
        if let Some(completion) = completion {
            self.field.setStringValue(&NSString::from_str(&completion));
            if let Some(editor) = self.field.currentEditor() {
                let start = typed.encode_utf16().count();
                let end = completion.encode_utf16().count();
                editor.setSelectedRange(NSRange::new(start, end - start));
            }
        }
        if items.is_empty() {
            self.hide();
            return;
        }
        let mtm = MainThreadMarker::from(target);
        let width = self.list_width();
        let rows: Vec<_> = items
            .iter()
            .enumerate()
            .map(|(index, item)| suggestion_row(mtm, target, index, item, width - 2.0 * PADDING))
            .collect();
        for row in self.rows.borrow().iter() {
            row.removeFromSuperview();
        }
        for row in &rows {
            self.list.addSubview(row);
        }
        self.rows.replace(rows);
        self.items.replace(items);
        self.selected.set(None);
        self.highlight();
        self.panel.setHidden(false);
        self.place();
    }

    pub fn hide(&self) {
        self.panel.setHidden(true);
        self.selected.set(None);
    }

    /// Places the list under the address field at `address` in a window `width` wide.
    pub fn set_anchor(&self, address: NSRect, width: f64) {
        self.anchor.set((address, width));
        self.place();
    }

    fn list_width(&self) -> f64 {
        let (address, window_width) = self.anchor.get();
        address.size.width.max(MIN_WIDTH).min(window_width - address.origin.x - 8.0)
    }

    fn place(&self) {
        let (address, _) = self.anchor.get();
        let width = self.list_width();
        let count = self.rows.borrow().len();
        let height = count as f64 * ROW_HEIGHT + 2.0 * PADDING;
        let y = address.origin.y + address.size.height + GAP;
        self.panel.setFrame(rect(address.origin.x, y, width, height));
        self.list.setFrame(rect(0.0, 0.0, width, height));
        for (index, row) in self.rows.borrow().iter().enumerate() {
            row.setFrame(rect(
                PADDING,
                PADDING + index as f64 * ROW_HEIGHT,
                width - 2.0 * PADDING,
                ROW_HEIGHT,
            ));
        }
    }

    /// Whether a point of the content view lies on the visible list.
    pub fn covers(&self, x: f64, y: f64) -> bool {
        let frame = self.panel.frame();
        self.is_visible()
            && x >= frame.origin.x
            && y >= frame.origin.y
            && x < frame.origin.x + frame.size.width
            && y < frame.origin.y + frame.size.height
    }

    fn highlight(&self) {
        let selected = self.selected.get();
        for (index, row) in self.rows.borrow().iter().enumerate() {
            if let Some(layer) = row.layer() {
                let color = (selected == Some(index))
                    .then(|| NSColor::controlAccentColor().colorWithAlphaComponent(0.3).CGColor());
                layer.setBackgroundColor(color.as_deref());
            }
        }
    }

    /// Moves the selection by `step` rows; above the first row the typed text returns.
    fn move_selection(&self, step: isize) {
        let count = self.items.borrow().len() as isize;
        let next = match self.selected.get() {
            None if step > 0 => Some(0),
            None => Some(count - 1),
            Some(index) => {
                let index = index as isize + step;
                (0..count).contains(&index).then_some(index)
            },
        };
        self.selected.set(next.map(|index| index as usize));
        let text = match next {
            Some(index) => self.items.borrow()[index as usize].url.clone(),
            None => self.typed.borrow().clone(),
        };
        self.field.setStringValue(&NSString::from_str(&text));
        if let Some(editor) = self.field.currentEditor() {
            editor.setSelectedRange(NSRange::new(text.encode_utf16().count(), 0));
        }
        self.highlight();
    }

    /// A key command in the field; returns whether it was handled here.
    pub fn command(&self, selector: Sel) -> bool {
        let visible = self.is_visible() && !self.items.borrow().is_empty();
        if selector == sel!(moveDown:) && visible {
            self.move_selection(1);
            true
        } else if selector == sel!(moveUp:) && visible {
            self.move_selection(-1);
            true
        } else if selector == sel!(cancelOperation:) {
            // Esc closes the list first, then gives up editing (like Safari).
            if visible {
                self.hide();
            } else {
                self.send(UiCommand::AddressCancelled);
            }
            true
        } else {
            // deleteBackward:, deleteWordBackward:, deleteToBeginningOfLine:, …
            if selector.name().to_bytes().starts_with(b"delete") {
                self.deleting.set(true);
            }
            if selector == sel!(insertNewline:) {
                // The field's action then opens what it shows.
                self.hide();
            }
            false
        }
    }

    fn open(&self, index: usize) {
        let url = self.items.borrow().get(index).map(|item| item.url.clone());
        if let Some(url) = url {
            self.hide();
            self.send(UiCommand::Navigate(url));
        }
    }

    /// The list as JSON, for the debug socket.
    pub fn debug_state(&self) -> serde_json::Value {
        json!({
            "text": self.field.stringValue().to_string(),
            "typed": *self.typed.borrow(),
            "editing": self.editing(),
            "list_visible": self.is_visible(),
            "selected": self.selected.get(),
            "items": *self.items.borrow(),
        })
    }
}

/// One list row: icon, title and URL, with a transparent button over it for clicks.
fn suggestion_row(
    mtm: MainThreadMarker,
    target: &AddressDelegate,
    index: usize,
    item: &Suggestion,
    width: f64,
) -> Retained<NSView> {
    // Top-left origin, so that the title goes above the URL.
    let row = FlippedView::new(mtm);
    row.setWantsLayer(true);
    if let Some(layer) = row.layer() {
        layer.setCornerRadius(10.0);
    }

    let icon = NSImageView::imageViewWithImage(&symbol("clock", "Navštíveno", 13.0).expect("SF Symbol"), mtm);
    icon.setContentTintColor(Some(&NSColor::secondaryLabelColor()));
    icon.setFrame(rect(12.0, (ROW_HEIGHT - 18.0) / 2.0, 18.0, 18.0));
    row.addSubview(&icon);

    let title = if item.title.is_empty() { &item.display_url } else { &item.title };
    let label = |text: &str, font: Retained<NSFont>, color: Retained<NSColor>, y: f64, height: f64| {
        let field = NSTextField::labelWithString(&NSString::from_str(text), mtm);
        field.setFont(Some(&font));
        field.setTextColor(Some(&color));
        field.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
        field.setFrame(rect(40.0, y, width - 52.0, height));
        row.addSubview(&field);
    };
    label(
        title,
        NSFont::systemFontOfSize_weight(13.0, unsafe { NSFontWeightMedium }),
        NSColor::labelColor(),
        5.0,
        18.0,
    );
    label(&item.display_url, NSFont::systemFontOfSize(11.0), NSColor::secondaryLabelColor(), 23.0, 15.0);

    let button = unsafe {
        NSButton::buttonWithTitle_target_action(
            &NSString::from_str(""),
            Some(target),
            Some(sel!(openSuggestion:)),
            mtm,
        )
    };
    button.setBordered(false);
    button.setTransparent(true);
    button.setTag(index as isize);
    button.setToolTip(Some(&NSString::from_str(&item.url)));
    button.setFrame(rect(0.0, 0.0, width, ROW_HEIGHT));
    row.addSubview(&button);
    Retained::into_super(row)
}

define_class!(
    /// Delegate of the address field: reports typing and handles the list's keys and
    /// clicks.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "ServoBrowserAddressDelegate"]
    #[ivars = Rc<SuggestionList>]
    pub struct AddressDelegate;

    unsafe impl NSObjectProtocol for AddressDelegate {}

    unsafe impl NSControlTextEditingDelegate for AddressDelegate {
        #[unsafe(method(controlTextDidChange:))]
        fn control_text_did_change(&self, _notification: &NSNotification) {
            if let Some(command) = self.ivars().text_changed() {
                self.ivars().request(command);
            }
        }

        #[unsafe(method(controlTextDidEndEditing:))]
        fn control_text_did_end_editing(&self, _notification: &NSNotification) {
            self.ivars().hide();
        }

        #[unsafe(method(control:textView:doCommandBySelector:))]
        fn do_command(&self, _control: &NSControl, _text_view: &NSTextView, selector: Sel) -> bool {
            self.ivars().command(selector)
        }
    }

    unsafe impl NSTextFieldDelegate for AddressDelegate {}

    impl AddressDelegate {
        #[unsafe(method(openSuggestion:))]
        fn open_suggestion(&self, sender: &AnyObject) {
            let tag: isize = unsafe { msg_send![sender, tag] };
            self.ivars().open(tag as usize);
        }
    }
);

impl AddressDelegate {
    pub fn new(mtm: MainThreadMarker, list: Rc<SuggestionList>) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(list);
        unsafe { msg_send![super(this), init] }
    }

    pub fn list(&self) -> &SuggestionList {
        self.ivars()
    }
}
