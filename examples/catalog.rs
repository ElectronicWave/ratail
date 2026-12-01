//! Shared async state demo.
//!
//! Both routes read the same [`Task`]. Press `r` on either page: the request
//! runs once, and every page renders the same snapshot. Every fourth request
//! fails on purpose so the error path and previous-value retention are visible.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use ratail::{
    App, AppFlow, Context, InputEvent, KeyChord, KeyHint, KeyMap, NavAction, Page, PageEvent,
    Redraw, Router, Snapshot, Task,
};
use ratatui::Frame;
use ratatui::crossterm::event::KeyCode;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph};

type Catalog = (usize, Vec<String>);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Route {
    Dashboard,
    Details,
}

#[derive(Clone, Copy)]
enum Action {
    Reload,
    Details,
    Back,
}

struct Services {
    ui: UiService,
    catalog: CatalogService,
}

impl Services {
    fn new() -> Self {
        let ui = UiService::new();
        let catalog = CatalogService::new(ui.redraw());
        Self { ui, catalog }
    }

    fn catalog(&self) -> &CatalogService {
        &self.catalog
    }
}

impl Context for Services {
    type Route = Route;

    fn redraw(&self) -> &Redraw {
        self.ui.redraw()
    }
}

struct UiService {
    redraw: Redraw,
}

impl UiService {
    fn new() -> Self {
        Self {
            redraw: Redraw::new(),
        }
    }

    fn redraw(&self) -> &Redraw {
        &self.redraw
    }
}

struct CatalogService {
    catalog: Task<Catalog, String>,
    requests: AtomicUsize,
}

impl CatalogService {
    fn new(redraw: &Redraw) -> Self {
        Self {
            catalog: Task::with_redraw(redraw),
            requests: AtomicUsize::new(0),
        }
    }

    fn reload(&self) {
        if self.catalog.is_running() {
            return;
        }

        let request = self.requests.fetch_add(1, Ordering::Relaxed) + 1;
        self.catalog.spawn_once(move || load_catalog(request));
    }

    fn snapshot(&self) -> Arc<Snapshot<Catalog, String>> {
        self.catalog.snapshot()
    }

    fn requests(&self) -> usize {
        self.requests.load(Ordering::Relaxed)
    }
}

async fn load_catalog(request: usize) -> Result<Catalog, String> {
    tokio::time::sleep(Duration::from_millis(900)).await;

    if request % 4 == 3 {
        return Err(format!("simulated backend failure for request {request}"));
    }

    Ok((request, (1..=5).map(|i| format!("module-{i}")).collect()))
}

struct AppRouter;

impl Router<Services> for AppRouter {
    fn create(&mut self, _route: &Route, _ctx: &Services) -> Box<dyn Page<Services>> {
        Box::new(CatalogPage::new())
    }
}

struct CatalogPage {
    keys: KeyMap<Action>,
}

const DETAILS_HINT: KeyHint = KeyHint::from_static(KeyChord::char('d'), "details");
const BACK_HINT: KeyHint = KeyHint::from_static(KeyChord::plain(KeyCode::Backspace), "back");
const RELOAD_HINT: KeyHint = KeyHint::from_static(KeyChord::char('r'), "reload");

impl CatalogPage {
    fn new() -> Self {
        let mut keys = KeyMap::new();
        bind(
            &mut keys,
            KeyChord::char('d'),
            Action::Details,
            DETAILS_HINT.clone(),
        );
        bind(
            &mut keys,
            KeyChord::plain(KeyCode::Backspace),
            Action::Back,
            BACK_HINT.clone(),
        );
        bind(
            &mut keys,
            KeyChord::char('r'),
            Action::Reload,
            RELOAD_HINT.clone(),
        );

        Self { keys }
    }
}

fn bind(keys: &mut KeyMap<Action>, chord: KeyChord, action: Action, hint: KeyHint) {
    keys.bind_with_hint(chord, action, hint);
}

impl Page<Services> for CatalogPage {
    fn init(&mut self, ctx: &Services, route: &Route) {
        if *route == Route::Dashboard {
            ctx.catalog().reload();
        }
    }

    fn keybindings(&self, route: &Route) -> Vec<KeyHint> {
        match route {
            Route::Dashboard => vec![DETAILS_HINT.clone(), RELOAD_HINT.clone()],
            Route::Details => vec![BACK_HINT.clone(), RELOAD_HINT.clone()],
        }
    }

    fn on_input(&mut self, ctx: &Services, route: &Route, input: InputEvent) -> PageEvent<Route> {
        match self.keys.action_for(&input) {
            Some(Action::Reload) => {
                ctx.catalog().reload();
                PageEvent::Handled
            }
            Some(Action::Details) if *route == Route::Dashboard => {
                PageEvent::Navigate(NavAction::Push(Route::Details))
            }
            Some(Action::Back) if *route == Route::Details => PageEvent::Navigate(NavAction::Pop),
            _ => PageEvent::Ignored,
        }
    }

    fn render(&mut self, ctx: &Services, _route: &Route, frame: &mut Frame, area: Rect) {
        let mut lines = vec![Line::from(vec![
            Span::styled("Catalog", Style::default().add_modifier(Modifier::BOLD)),
            Span::raw(format!("   shared requests: {}", ctx.catalog().requests())),
        ])];
        lines.push(Line::default());
        lines.extend(catalog_lines(ctx.catalog().snapshot().as_ref()));
        frame.render_widget(Paragraph::new(lines).block(Block::bordered()), area);
    }
}

fn catalog_lines(snapshot: &Snapshot<Catalog, String>) -> Vec<Line<'static>> {
    let mut lines = match snapshot {
        Snapshot::Idle => vec![Line::from("not started")],
        Snapshot::Loading { .. } => vec![Line::from("loading...")],
        Snapshot::Ready(catalog) => return catalog_body(catalog),
        Snapshot::Error { error, .. } => vec![Line::from(format!("error: {error}"))],
        Snapshot::Cancelled { .. } => vec![Line::from("cancelled")],
    };

    match snapshot.previous() {
        Some(catalog) => {
            lines.push(Line::from(format!("keeping request {}", catalog.0)));
            lines.extend(catalog_body(catalog));
        }
        None => lines.push(Line::from("no previous result yet")),
    }
    lines
}

fn catalog_body((request, items): &Catalog) -> Vec<Line<'static>> {
    let mut lines = vec![Line::from(format!(
        "request {request} · {} modules",
        items.len()
    ))];
    lines.extend(
        items
            .iter()
            .map(|name| Line::from(format!("  {name}  (updated in request {request})"))),
    );
    lines
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> std::io::Result<()> {
    let mut app = App::new(Services::new(), AppRouter, Route::Dashboard);
    app.bind_global(
        KeyChord::ctrl('q'),
        KeyHint::new(KeyChord::ctrl('q'), "quit"),
        |_| {
        AppFlow::Exit
    });

    let mut terminal = ratatui::init();
    let result = app.run(&mut terminal).await;
    ratatui::restore();
    result
}
