//! The switch row at the top of the tray menu (NW-65): a native view with
//! the title, the state line under it and an `NSSwitch` on the right, put
//! over the menu's first item (the Connected check row).
//!
//! This file is nest-app's one unsafe exception (AGENTS.md): AppKit calls
//! only. Every decision (texts, accessibility label, on/off, enabled) is
//! made in safe code, `nest_ui::view::switch_row`, and arrives here as a
//! [`SwitchRow`]; a click on the switch runs the tray's own click path for
//! that row (the in-flight guard, the pending toggle and the error row stay
//! in `tray.rs`), and the start of menu tracking runs the tray's "menu
//! opened" path. Everything here runs on the main thread: [`install`] and
//! [`show`] take a [`MainThreadMarker`], and AppKit calls the two methods
//! of [`SwitchTarget`] on the main thread.
//!
//! How the view finds its item. Tauri does not expose the muda menu or its
//! items (`Menu::inner` is `pub(crate)`, tauri-2.12.7 src/menu/menu.rs:243;
//! the wrappers' fields are private, src/menu/mod.rs:73-79). It does give
//! tray-icon's `TrayIcon` (`with_inner_tray_icon`, src/tray/mod.rs:647-653),
//! and that gives the `NSStatusItem` (tray-icon-0.25.1 src/lib.rs:580-582).
//! tray-icon puts the menu on the status item only while it shows it:
//! `setMenu(menu)`, `performClick`, `setMenu(None)`
//! (src/platform_impl/macos/mod.rs:478-486). So when menu tracking begins
//! (`NSMenuDidBeginTrackingNotification`, posted before the menu is drawn)
//! [`SwitchTarget`] reads the status item's menu; if its first item has the
//! switch row's title (muda sets the title from the label:
//! muda-0.20.0 src/platform_impl/macos/ns_menu_item.rs:61, mod.rs:269), that
//! item gets the view (`NSMenuItem.view`). If any step finds something else,
//! no view is attached and the plain check row stays: a click on it does the
//! same thing.

#![allow(unsafe_code)]

use std::cell::RefCell;
use std::rc::Rc;

use nest_ui::view::SwitchRow;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObjectProtocol};
use objc2::{MainThreadOnly, Message, define_class, msg_send, sel};
use objc2_app_kit::{
    NSAccessibility, NSAutoresizingMaskOptions, NSColor, NSControlSize, NSControlStateValueOff,
    NSControlStateValueOn, NSFont, NSMenuDidBeginTrackingNotification, NSMenuItem, NSStatusItem,
    NSSwitch, NSTextField, NSView,
};
use objc2_foundation::{
    MainThreadMarker, NSNotification, NSNotificationCenter, NSObject, NSPoint, NSRect, NSSize,
    NSString,
};

/// The view's size before the menu stretches it to its own width (points).
const WIDTH: f64 = 240.0;
const HEIGHT: f64 = 40.0;
/// Left and right inset of the content (menu item text starts about here).
const INSET: f64 = 14.0;

define_class!(
    /// Receives the switch's action and the menu-tracking notification.
    /// The one instance is never freed ([`install`]).
    #[unsafe(super(NSObject))]
    #[name = "NestworkMenuSwitchTarget"]
    #[thread_kind = MainThreadOnly]
    struct SwitchTarget;

    unsafe impl NSObjectProtocol for SwitchTarget {}

    impl SwitchTarget {
        // AppKit calls these two; a panic must not unwind into it. Every
        // `STATE` access goes through `with_state` / `with_state_mut`,
        // which give up quietly when the state is not there or is borrowed.

        #[unsafe(method(switchClicked:))]
        fn switch_clicked(&self, _sender: Option<&AnyObject>) {
            // Take the callback out first: it re-enters `show` (the tray
            // refreshes on the main thread at once).
            if let Some(on_click) = with_state(|s| s.on_click.clone()) {
                on_click();
            }
            // The switch shows Rayfish's state, which changes only when
            // Rayfish says so: undo the flip the click made.
            with_state(|s| {
                if let Some(v) = &s.view {
                    v.apply(&s.latest);
                }
            });
        }

        #[unsafe(method(menuDidBeginTracking:))]
        fn menu_did_begin_tracking(&self, _note: &NSNotification) {
            let mtm = MainThreadMarker::from(self);
            // Attach first; then tell the tray, outside the borrow (it
            // re-enters `show`).
            let on_open = with_state_mut(|s| s.attach(mtm).then(|| s.on_open.clone())).flatten();
            if let Some(on_open) = on_open {
                on_open();
            }
        }
    }
);

impl SwitchTarget {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = mtm.alloc().set_ivars(());
        // SAFETY: `init` on an `NSObject` subclass with no ivars to set up.
        unsafe { msg_send![super(this), init] }
    }
}

/// The views of one attached switch row.
struct SwitchView {
    /// The menu item the view is set on.
    item: Retained<NSMenuItem>,
    title: Retained<NSTextField>,
    line: Retained<NSTextField>,
    switch: Retained<NSSwitch>,
}

impl SwitchView {
    fn new(mtm: MainThreadMarker, item: Retained<NSMenuItem>, target: &SwitchTarget) -> Self {
        let rect =
            |x: f64, y: f64, w: f64, h: f64| NSRect::new(NSPoint::new(x, y), NSSize::new(w, h));
        let root = NSView::initWithFrame(mtm.alloc(), rect(0.0, 0.0, WIDTH, HEIGHT));
        root.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable);

        let switch = NSSwitch::new(mtm);
        switch.setControlSize(NSControlSize::Small);
        switch.sizeToFit();
        let size = switch.frame().size;
        switch.setFrame(rect(
            WIDTH - INSET - size.width,
            ((HEIGHT - size.height) / 2.0).round(),
            size.width,
            size.height,
        ));
        switch.setAutoresizingMask(NSAutoresizingMaskOptions::ViewMinXMargin);
        let target: &AnyObject = target;
        // SAFETY: a control does not retain its target; this target is the
        // one `SwitchTarget`, which is never freed (`install` keeps one
        // retain of it that is never released), so the switch never sends
        // to a freed object. It implements `switchClicked:`, which takes
        // the sender.
        unsafe {
            switch.setTarget(Some(target));
            switch.setAction(Some(sel!(switchClicked:)));
        }

        let text_width = WIDTH - 2.0 * INSET - size.width - 8.0;
        let title = NSTextField::labelWithString(&NSString::from_str(""), mtm);
        title.setFont(Some(&NSFont::boldSystemFontOfSize(13.0)));
        title.setFrame(rect(INSET, 20.0, text_width, 17.0));
        title.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable);

        let line = NSTextField::labelWithString(&NSString::from_str(""), mtm);
        line.setFont(Some(&NSFont::systemFontOfSize(11.0)));
        line.setTextColor(Some(&NSColor::secondaryLabelColor()));
        line.setFrame(rect(INSET, 4.0, text_width, 15.0));
        line.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable);

        root.addSubview(&title);
        root.addSubview(&line);
        root.addSubview(&switch);
        item.setView(Some(&root));
        SwitchView {
            item,
            title,
            line,
            switch,
        }
    }

    fn apply(&self, row: &SwitchRow) {
        self.title.setStringValue(&NSString::from_str(&row.title));
        self.line.setStringValue(&NSString::from_str(&row.line));
        self.switch
            .setAccessibilityLabel(Some(&NSString::from_str(&row.accessibility_label)));
        self.switch.setState(if row.on {
            NSControlStateValueOn
        } else {
            NSControlStateValueOff
        });
        self.switch.setEnabled(row.enabled);
    }
}

/// Everything the switch row needs between calls (main thread only).
struct Installed {
    status_item: Retained<NSStatusItem>,
    target: Retained<SwitchTarget>,
    on_click: Rc<dyn Fn()>,
    on_open: Rc<dyn Fn()>,
    /// The newest model: what the view shows. Its `item_title()` is the
    /// title the switch row's menu item has now.
    latest: SwitchRow,
    /// The view on screen, if one was attached.
    view: Option<SwitchView>,
}

impl Installed {
    /// Menu tracking began. True when it is our menu (the status item has
    /// a menu only while tray-icon shows ours); then the view goes on its
    /// first item when that is the switch row (module docs).
    fn attach(&mut self, mtm: MainThreadMarker) -> bool {
        let Some(menu) = self.status_item.menu(mtm) else {
            return false;
        };
        let Some(item) = menu.itemAtIndex(0) else {
            return true;
        };
        if item.title().to_string() != self.latest.item_title() {
            return true;
        }
        let current = self
            .view
            .as_ref()
            .is_some_and(|v| std::ptr::eq(&*v.item, &*item) && item.view().is_some());
        if !current {
            // A new menu (rebuilt since the last time): a new view.
            self.view = Some(SwitchView::new(mtm, item, &self.target));
        }
        if let Some(v) = &self.view {
            v.apply(&self.latest);
        }
        true
    }
}

thread_local! {
    /// Set once by [`install`]; never replaced or cleared.
    static STATE: RefCell<Option<Installed>> = const { RefCell::new(None) };
}

/// `f` on the installed state; `None` (and `f` not run) when there is none,
/// it is borrowed mutably, or the thread is shutting down. Never panics.
fn with_state<T>(f: impl FnOnce(&Installed) -> T) -> Option<T> {
    STATE
        .try_with(|cell| cell.try_borrow().ok()?.as_ref().map(f))
        .ok()
        .flatten()
}

/// As [`with_state`], mutably; `None` when the state is borrowed at all.
fn with_state_mut<T>(f: impl FnOnce(&mut Installed) -> T) -> Option<T> {
    STATE
        .try_with(|cell| cell.try_borrow_mut().ok()?.as_mut().map(f))
        .ok()
        .flatten()
}

/// Start drawing the switch row on `status_item`'s menu. `on_click` runs
/// when the switch is clicked, `on_open` when our menu begins tracking
/// (before it is drawn); both on the main thread, never inside a borrow of
/// the state. Only the first call does anything: later calls return at
/// once, so the target AppKit holds is never replaced.
pub fn install(
    mtm: MainThreadMarker,
    status_item: &NSStatusItem,
    row: SwitchRow,
    on_click: impl Fn() + 'static,
    on_open: impl Fn() + 'static,
) {
    // Not installed yet, and the state is free (else: do nothing).
    let fresh = STATE
        .try_with(|cell| cell.try_borrow().is_ok_and(|s| s.is_none()))
        .unwrap_or(false);
    if !fresh {
        return;
    }
    let target = SwitchTarget::new(mtm);
    // Keep the target alive for the rest of the process: neither the
    // switch (a control's target) nor the notification center (an
    // observer) retains it. One small object, made once.
    std::mem::forget(target.clone());
    // SAFETY: the observer is that never-freed target, so the center never
    // calls a freed object; it implements `menuDidBeginTracking:`, which
    // takes the notification. The name is AppKit's constant.
    unsafe {
        NSNotificationCenter::defaultCenter().addObserver_selector_name_object(
            &target,
            sel!(menuDidBeginTracking:),
            Some(NSMenuDidBeginTrackingNotification),
            None,
        );
    }
    let _ = STATE.try_with(|cell| {
        if let Ok(mut s) = cell.try_borrow_mut() {
            *s = Some(Installed {
                status_item: status_item.retain(),
                target,
                on_click: Rc::new(on_click),
                on_open: Rc::new(on_open),
                latest: row,
                view: None,
            });
        }
    });
}

/// The model changed: remember it, and update the view if one is attached
/// (the menu may be open).
pub fn show(_mtm: MainThreadMarker, row: &SwitchRow) {
    with_state_mut(|s| {
        s.latest = row.clone();
        if let Some(v) = &s.view {
            v.apply(row);
        }
    });
}
