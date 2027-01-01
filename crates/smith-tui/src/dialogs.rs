//! Full-screen questions, one after another: setup steps that the terminal UI shows but doesn't decide.

use std::io;

use futures_util::Stream;
use futures_util::future::{FutureExt, LocalBoxFuture};
use ratatui::Terminal;
use ratatui::backend::Backend;
use ratatui::crossterm::event::Event;

use crate::appearance::Appearance;
use crate::picker::{Picker, SecretInput};
use crate::{ask_secret_on_with, pick_on_with, ui};

/// What a host can ask the user. `None`: they went back.
pub trait Dialogs {
    fn pick(&mut self, picker: Picker) -> LocalBoxFuture<'_, io::Result<Option<usize>>>;
    fn ask(&mut self, input: SecretInput) -> LocalBoxFuture<'_, io::Result<Option<String>>>;
    /// Shows `text` alone on screen, for work that takes a moment.
    fn message(&mut self, text: &str) -> io::Result<()>;
}

/// [`Dialogs`] on a terminal and its input.
pub(crate) struct Screen<'a, B: Backend, S> {
    pub(crate) terminal: &'a mut Terminal<B>,
    pub(crate) input: &'a mut S,
    pub(crate) appearance: Appearance,
}

impl<B, S> Dialogs for Screen<'_, B, S>
where
    B: Backend,
    B::Error: std::error::Error + Send + Sync + 'static,
    S: Stream<Item = io::Result<Event>> + Unpin,
{
    fn pick(&mut self, picker: Picker) -> LocalBoxFuture<'_, io::Result<Option<usize>>> {
        async move {
            let chosen =
                pick_on_with(self.terminal, &mut *self.input, picker, self.appearance).await?;
            Ok(chosen.map(|(index, _)| index))
        }
        .boxed_local()
    }

    fn ask(&mut self, input: SecretInput) -> LocalBoxFuture<'_, io::Result<Option<String>>> {
        ask_secret_on_with(self.terminal, &mut *self.input, input, self.appearance).boxed_local()
    }

    fn message(&mut self, text: &str) -> io::Result<()> {
        let appearance = self.appearance;
        self.terminal
            .draw(|frame| ui::draw_message(frame, text, appearance))
            .map_err(io::Error::other)?;
        Ok(())
    }
}
