//! Terminal raw-mode, alternate-screen, Kitty keyboard flags, and input stream wrappers.

use std::io;
use std::sync::atomic::{AtomicBool, Ordering};

use crossterm::event::{
    DisableBracketedPaste, DisableFocusChange, DisableMouseCapture, EnableBracketedPaste,
    EnableFocusChange, EnableMouseCapture, Event, EventStream, KeyboardEnhancementFlags,
    PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
};
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
    supports_keyboard_enhancement,
};
use futures_util::Stream;

/// Tracks whether we pushed Kitty keyboard enhancement flags, so restore/suspend pops them cleanly.
static KITTY_KEYBOARD_ENABLED: AtomicBool = AtomicBool::new(false);

fn push_kitty_keyboard() {
    if supports_keyboard_enhancement().unwrap_or(false)
        && crossterm::execute!(
            io::stdout(),
            PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)
        )
        .is_ok()
    {
        KITTY_KEYBOARD_ENABLED.store(true, Ordering::Release);
    }
}

fn pop_kitty_keyboard() {
    if KITTY_KEYBOARD_ENABLED.swap(false, Ordering::AcqRel) {
        let _ = crossterm::execute!(io::stdout(), PopKeyboardEnhancementFlags);
    }
}

pub(crate) fn enter_terminal_modes() {
    let _ = crossterm::execute!(
        io::stdout(),
        EnableBracketedPaste,
        EnableMouseCapture,
        EnableFocusChange
    );
    push_kitty_keyboard();
}

pub(crate) fn suspend_for_editor() {
    pop_kitty_keyboard();
    let _ = crossterm::execute!(
        io::stdout(),
        DisableFocusChange,
        DisableMouseCapture,
        DisableBracketedPaste,
        LeaveAlternateScreen
    );
    let _ = disable_raw_mode();
}

pub(crate) fn resume_from_editor() {
    let _ = enable_raw_mode();
    let _ = crossterm::execute!(
        io::stdout(),
        EnterAlternateScreen,
        EnableBracketedPaste,
        EnableMouseCapture,
        EnableFocusChange
    );
    push_kitty_keyboard();
}

pub(crate) fn restore_terminal_modes() {
    pop_kitty_keyboard();
    let _ = crossterm::execute!(
        io::stdout(),
        DisableFocusChange,
        DisableMouseCapture,
        DisableBracketedPaste
    );
    let _ = ratatui::try_restore();
}

/// Wraps `&mut Option<EventStream>` so external editors (`$EDITOR`) can drop the crossterm reader cleanly before
/// taking over stdin, then recreate it when returning to the TUI.
pub(crate) struct LiveInput<'a> {
    pub(crate) events: &'a mut Option<EventStream>,
}

impl LiveInput<'_> {
    fn suspend(&mut self) {
        *self.events = None;
    }

    fn resume(&mut self) {
        *self.events = Some(EventStream::new());
    }
}

impl Stream for LiveInput<'_> {
    type Item = io::Result<Event>;

    fn poll_next(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        let stream = self.events.get_or_insert_with(EventStream::new);
        std::pin::Pin::new(stream).poll_next(cx)
    }
}

pub(crate) trait InputStream: Stream<Item = io::Result<Event>> + Unpin {
    fn suspend(&mut self) {}
    fn resume(&mut self) {}
}

impl InputStream for LiveInput<'_> {
    fn suspend(&mut self) {
        LiveInput::suspend(self);
    }
    fn resume(&mut self) {
        LiveInput::resume(self);
    }
}

pub(crate) struct PlainInput<S>(pub(crate) S);

impl<S: Stream<Item = io::Result<Event>> + Unpin> Stream for PlainInput<S> {
    type Item = io::Result<Event>;

    fn poll_next(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        std::pin::Pin::new(&mut self.0).poll_next(cx)
    }
}

impl<S: Stream<Item = io::Result<Event>> + Unpin> InputStream for PlainInput<S> {}
