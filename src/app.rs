use std::future::poll_fn;
use std::io;

use futures_core::Stream;
use ratatui::DefaultTerminal;
use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{
    DisableMouseCapture, EnableMouseCapture, Event, EventStream, KeyEvent, MouseButton, MouseEvent,
    MouseEventKind,
};
use ratatui::crossterm::execute;
use ratatui::layout::{Constraint, Layout, Position, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::context::Context;
use crate::input::{HitMap, InputEvent, KeyChord, KeyHint, MouseNormalizer};
use crate::navigator::{Navigator, PageOutcome, Router};

/// Controls the application loop after a global key action runs.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AppFlow {
    Continue,
    Exit,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum EventOutcome {
    Ignored,
    Handled,
    Exit,
}

pub struct App<C: Context, R: Router<C>> {
    context: C,
    navigator: Navigator<C, C::Route, R>,
    globals: Vec<GlobalBinding<C>>,
    hint_renderer: Option<Box<HintRenderer<C>>>,
    mouse_capture: bool,
    mouse: MouseNormalizer,
    body_area: Rect,
    footer_hits: HitMap<KeyChord>,
}

struct GlobalBinding<C: Context> {
    chord: KeyChord,
    hint: KeyHint,
    action: Box<dyn FnMut(&mut C) -> AppFlow>,
}

type HintRenderer<C> = dyn FnMut(&C, &[KeyHint], Rect, &mut Buffer, &mut HitMap<KeyChord>);

impl<C: Context, R: Router<C>> App<C, R> {
    pub fn new(context: C, router: R, root: C::Route) -> Self {
        let navigator = Navigator::new(router, root, &context);

        Self {
            context,
            navigator,
            globals: Vec::new(),
            hint_renderer: None,
            mouse_capture: false,
            mouse: MouseNormalizer::new(),
            body_area: Rect::ZERO,
            footer_hits: HitMap::new(),
        }
    }

    pub fn context(&self) -> &C {
        &self.context
    }

    pub fn context_mut(&mut self) -> &mut C {
        &mut self.context
    }

    pub fn navigator(&self) -> &Navigator<C, C::Route, R> {
        &self.navigator
    }

    pub fn navigator_mut(&mut self) -> &mut Navigator<C, C::Route, R> {
        &mut self.navigator
    }

    /// Binds an application-wide key.
    ///
    /// Global chords are reserved for the application and are resolved before
    /// the current page sees the key. A page cannot shadow a global binding;
    /// if a page needs a chord, do not register it globally.
    pub fn bind_global<F>(&mut self, chord: KeyChord, hint: KeyHint, action: F)
    where
        F: FnMut(&mut C) -> AppFlow + 'static,
    {
        self.globals.push(GlobalBinding {
            chord,
            hint,
            action: Box::new(action),
        });
    }

    /// Replaces the default one-line footer hint renderer.
    ///
    /// The renderer receives the application context, the merged page and
    /// global hints, the footer area, the buffer, and a [`HitMap`] to register
    /// clickable hint regions. Use [`hint_line`] to keep the default layout and
    /// restyle its spans, or draw a completely different widget.
    pub fn set_hint_renderer<F>(&mut self, renderer: F)
    where
        F: FnMut(&C, &[KeyHint], Rect, &mut Buffer, &mut HitMap<KeyChord>) + 'static,
    {
        self.hint_renderer = Some(Box::new(renderer));
    }

    /// Enables or disables terminal mouse capture while [`App::run`] is active.
    ///
    /// Mouse capture is disabled by default so keyboard-only applications leave
    /// native terminal text selection untouched.
    pub fn set_mouse_capture(&mut self, enabled: bool) {
        self.mouse_capture = enabled;
    }

    /// Enables terminal mouse capture while [`App::run`] is active.
    pub fn enable_mouse(&mut self) {
        self.set_mouse_capture(true);
    }

    /// Runs the application on the current tokio runtime.
    ///
    /// The loop wakes on terminal events and on task repaint signals, so there
    /// is no frame interval to tune. A repaint signal polls the current page
    /// before the next frame. Unhandled input events do not trigger a redraw.
    pub async fn run(&mut self, terminal: &mut DefaultTerminal) -> io::Result<()> {
        let _mouse_guard = MouseCaptureGuard::acquire(self.mouse_capture)?;
        let mut events = EventStream::new();
        let mut dirty = true;

        loop {
            if dirty {
                terminal.draw(|frame| self.render(frame))?;
                dirty = false;
            }

            let redraw = self.context.redraw().clone();
            tokio::select! {
                biased;
                event = poll_fn(|cx| std::pin::Pin::new(&mut events).poll_next(cx)) => {
                    match event {
                        Some(Ok(Event::Key(key))) => {
                            match self.handle_key(key) {
                                EventOutcome::Exit => break,
                                EventOutcome::Handled => dirty = true,
                                EventOutcome::Ignored => {}
                            }
                        }
                        Some(Ok(Event::Mouse(mouse))) => {
                            match self.handle_mouse(mouse) {
                                EventOutcome::Exit => break,
                                EventOutcome::Handled => dirty = true,
                                EventOutcome::Ignored => {}
                            }
                        }
                        Some(Ok(Event::Paste(text))) => {
                            self.mouse.reset();
                            match self
                                .navigator
                                .handle_input(&self.context, InputEvent::Paste(text))
                            {
                                PageOutcome::Exit => break,
                                PageOutcome::Handled => dirty = true,
                                PageOutcome::Ignored => {}
                            }
                        }
                        Some(Ok(Event::Resize(_, _))) => {
                            self.mouse.reset();
                            dirty = true;
                        }
                        Some(Ok(_)) => {}
                        Some(Err(error)) => return Err(error),
                        None => break,
                    }
                }
                _ = redraw.requested() => {
                    match self.navigator.poll_current(&self.context) {
                        PageOutcome::Exit => break,
                        PageOutcome::Handled => {
                            self.mouse.reset();
                        }
                        PageOutcome::Ignored => {}
                    }
                    dirty = true;
                }
            }
        }

        Ok(())
    }

    fn handle_key(&mut self, key: KeyEvent) -> EventOutcome {
        let Some(chord) = KeyChord::from_event(&key) else {
            return EventOutcome::Ignored;
        };

        self.mouse.reset();
        self.handle_chord(chord)
    }

    fn handle_chord(&mut self, chord: KeyChord) -> EventOutcome {
        if let Some(index) = self
            .globals
            .iter()
            .position(|binding| binding.chord == chord)
        {
            return match (self.globals[index].action)(&mut self.context) {
                AppFlow::Continue => EventOutcome::Handled,
                AppFlow::Exit => EventOutcome::Exit,
            };
        }

        match self
            .navigator
            .handle_input(&self.context, InputEvent::Key(chord))
        {
            PageOutcome::Ignored => EventOutcome::Ignored,
            PageOutcome::Handled => EventOutcome::Handled,
            PageOutcome::Exit => EventOutcome::Exit,
        }
    }

    fn handle_mouse(&mut self, mouse: MouseEvent) -> EventOutcome {
        if !self
            .body_area
            .contains(Position::new(mouse.column, mouse.row))
        {
            self.mouse.reset();
            if mouse.kind == MouseEventKind::Down(MouseButton::Left)
                && let Some(hit) = self.footer_hits.hit_copied(mouse.column, mouse.row)
            {
                return self.handle_chord(hit.id);
            }
            return EventOutcome::Ignored;
        }

        let Some(input) = self.mouse.normalize(&mouse) else {
            return EventOutcome::Ignored;
        };

        match self
            .navigator
            .handle_input(&self.context, InputEvent::Mouse(input))
        {
            PageOutcome::Ignored => EventOutcome::Ignored,
            PageOutcome::Handled => EventOutcome::Handled,
            PageOutcome::Exit => EventOutcome::Exit,
        }
    }

    fn render(&mut self, frame: &mut Frame) {
        self.footer_hits.clear();
        let hints = self.hints();
        let area = frame.area();

        if hints.is_empty() {
            self.body_area = area;
            self.navigator.render(&self.context, frame, area);
            return;
        }

        let [body, footer] =
            Layout::vertical([Constraint::Min(0), Constraint::Length(1)]).areas(area);

        self.body_area = body;
        self.navigator.render(&self.context, frame, body);

        match &mut self.hint_renderer {
            Some(renderer) => renderer(
                &self.context,
                &hints,
                footer,
                frame.buffer_mut(),
                &mut self.footer_hits,
            ),
            None => {
                register_default_hint_hits(&hints, footer, &mut self.footer_hits);
                frame.render_widget(Paragraph::new(hint_line(&hints)), footer);
            }
        }
    }

    fn hints(&self) -> Vec<KeyHint> {
        let mut hints = self.navigator.keybindings();
        hints.extend(self.globals.iter().map(|binding| binding.hint.clone()));
        hints
    }
}

/// Builds the default footer line from merged hints.
pub fn hint_line(hints: &[KeyHint]) -> Line<'static> {
    let mut spans = Vec::new();
    for (index, hint) in hints.iter().enumerate() {
        if index > 0 {
            spans.push(Span::raw("  "));
        }
        spans.push(Span::styled(
            hint.display(),
            Style::default().add_modifier(Modifier::BOLD),
        ));
        spans.push(Span::raw(format!(" {}", hint.description)));
    }
    Line::from(spans)
}

fn register_default_hint_hits(hints: &[KeyHint], area: Rect, hits: &mut HitMap<KeyChord>) {
    if area.is_empty() {
        return;
    }

    let mut x = area.x;
    let right = area.right();
    for (index, hint) in hints.iter().enumerate() {
        if index > 0 {
            x = x.saturating_add(2);
        }
        let key_display = hint.display();
        let item_width = (key_display.chars().count() + 1 + hint.description.chars().count()) as u16;
        let width = item_width.min(right.saturating_sub(x));
        if width == 0 {
            break;
        }
        if let Some(chord) = hint.chord {
            hits.register(Rect::new(x, area.y, width, 1), chord);
        }
        x = x.saturating_add(width);
    }
}

struct MouseCaptureGuard {
    enabled: bool,
}

impl MouseCaptureGuard {
    fn acquire(enabled: bool) -> io::Result<Self> {
        if enabled {
            execute!(io::stdout(), EnableMouseCapture)?;
        }
        Ok(Self { enabled })
    }
}

impl Drop for MouseCaptureGuard {
    fn drop(&mut self) {
        if self.enabled {
            let _ = execute!(io::stdout(), DisableMouseCapture);
        }
    }
}
