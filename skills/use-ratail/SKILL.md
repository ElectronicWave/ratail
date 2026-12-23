---
name: use-ratail
description: Use this skill whenever you build or change a ratatui terminal app that depends on ratail, including adding a page, wiring a route, sharing async data through Task, handling keys, or debugging lifecycle and repaint behavior. Trigger it when Cargo.toml contains ratail, when the user mentions Page, Context, Task, NavAction, KeyMap, or PageEvent in a ratatui project, or when they ask to convert a ratatui app to ratail. Do not use it for plain ratatui apps that do not depend on ratail.
---

# Use ratail

Ratail is an async ratatui kernel. Pages are synchronous state machines, shared services live in a typed `Context`, and async work lives in cloneable `Task<T, E>` values. There is no global action channel or central dispatcher by default.

## Inspect the project first

Before writing code, check the local version of ratail:

- Read `Cargo.toml` for the dependency path or version.
- If the project uses a local path, read `src/lib.rs` and the relevant modules. If it uses a published version, read the installed crate source when the API is not obvious.
- Find the existing route type, shared services, global keys, and any footer or layout assumptions.

The API is small, but guessing from a different version is the fastest way to produce code that does not compile.

## Wiring order

1. Define the route type, group domain services under `Services`, and implement `Context` on that aggregate.
2. Implement `Router<C>` so each route produces a boxed page.
3. Implement `Page<C>` for each page.
4. Build `App::new(context, router, root)` and run it inside a tokio runtime.
5. Register application-wide keys with `App::bind_global`.

For a new app or a large rewrite, read [references/app-skeleton.md](references/app-skeleton.md) and adapt it. The skeleton is intentionally complete so the pieces line up, but keep the project's existing module layout and naming.

## Context and routes

For a multi-domain app, model `Services` as the composition root rather than a
bag of every `Task`. Group related state and intents into domain services, keep
their fields private, and expose them through accessors on `Services`:

```rust
struct Services {
    ui: UiService,
    catalog: CatalogService,
}

impl Services {
    fn ui(&self) -> &UiService {
        &self.ui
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
```

- One `UiService` owns the `Redraw`; inject it into every domain service constructor.
- Each service owns its own `Task`/`TaskCache` and exposes intent methods (`reload`, `save`, `sign_in`) plus read-only snapshot or task accessors.
- Pages call service methods such as `ctx.catalog().reload()`; they do not call `spawn_once` or construct tasks directly.
- A small app with one or two tasks can keep a flat `Services`; split services once state or intents begin to cluster.
- Put cross-service orchestration on `Services`, for example reloading dependents after a config change.
- `Context` requires `Sized + Send + Sync + 'static`. `Route` requires `Clone + Send + Sync + 'static`. Keep services shareable and avoid exposing `&mut` state.
- `Router::create` receives `&C`, so page construction can read services.

## Shared async state

Inside a domain service constructor, create tasks with `Task::with_redraw(redraw)`
from the injected `Redraw`. For a page-local task, use
`Task::with_redraw(ctx.redraw())`. `Task::new()` works, but it does not wake the
event loop when a run finishes.

- `spawn_once` starts a future only when no run is in flight and returns whether it started. It takes `FnOnce() -> Future<Output = Result<T, E>>`.
- `Snapshot` is `Idle`, `Loading { previous }`, `Ready(Arc<T>)`, `Error { error, previous }`, or `Cancelled { previous }`.
- `Loading` and `Error` retain the previous value. Read it with `snapshot.previous()` and render stale data next to the error.
- `value()` returns data only for `Ready`; `error()` returns an error only for `Error`.
- `view()` returns `SnapshotView { status, data, error }`. `data` is `Ready` data or the retained previous value, and `error` remains visible when stale data is rendered.
- `cancel()` records `Cancelled`; `reset()` returns `false` while a run is active.
- A task keeps one latest result. Progress streams, retry queues, and multiple consumers belong in a service, not in `Task`.

Store a task in a domain service when several pages need the same result. A page-local task is also valid if it has a `Redraw`.

When the request depends on a parameter (driver, account, route id), use `TaskCache<K, T, E>` instead of one shared `Task`. It is a keyed LRU query cache, not a `useEffect` dependency list. It holds at most 32 entries by default; inserting a new key evicts the least recently used entry and cancels its in-flight request. Use `TaskCache::with_capacity` to choose another bound. Each key keeps its own snapshot, so switching parameters never overwrites another result. `spawn_once` takes the key and passes it to the request function:

```rust
struct CatalogService {
    catalogs: TaskCache<Driver, Catalog, Error>,
}

impl CatalogService {
    fn catalog(&self, driver: Driver) -> Task<Catalog, Error> {
        self.catalogs.get_or_create(&driver)
    }

    fn load_catalog(&self, driver: Driver) -> bool {
        self.catalogs.spawn_once(driver, load_catalog)
    }
}
```

For multiple parameters, use a tuple or a struct deriving `Clone + Eq + Hash` as the key. Use `snapshot` for cheap reads that do not create an entry or change LRU recency. Use `get`, `get_or_create`, or `spawn_once` when a read should count as use, and `remove`/`clear` to cancel and evict early.

```rust
match &*ctx.catalog().snapshot() {
    Snapshot::Idle => {}
    Snapshot::Loading { previous } => {}
    Snapshot::Ready(catalog) => {}
    Snapshot::Error { error, previous } => {}
    Snapshot::Cancelled { previous } => {}
}
```

## Pages, keys, and actions

`Action` is not a ratail type. Define a small `Clone + Copy` enum per page or focus scope, or match `KeyEvent` directly. `KeyMap<A>::action_for` requires `A: Copy`.

Every `Page` method receives the route that owns the page:

```rust
fn on_input(&mut self, ctx: &Services, route: &Route, input: InputEvent) -> PageEvent<Route> {
    match self.keys.action_for(&input) {
        Some(HomeAction::Reload) => {
            ctx.catalog().reload();
            PageEvent::Handled
        }
        Some(HomeAction::Details) if *route == Route::Home => {
            PageEvent::Navigate(NavAction::Push(Route::Details))
        }
        _ => PageEvent::Ignored,
    }
}
```

Use the passed `route` instead of storing a second copy on the page. A page that serves several routes can branch on it in `on_key`, `keybindings`, and `render` without duplicating navigation state.

```rust
fn keybindings(&self, route: &Route) -> Vec<KeyHint> {
    match route {
        Route::Home => vec![KeyHint::new("d", "details")],
        Route::Details => vec![KeyHint::new("Esc", "back")],
    }
}
```

- Global bindings are reserved chords: the app resolves them before `page.on_key`, so a page cannot shadow them.
- `PageEvent::Ignored` leaves the key unhandled by the page.
- `PageEvent::Handled` stops further page-level routing; global chords were already resolved.
- `PageEvent::Navigate` applies navigation.
- `PageEvent::Exit` stops the application loop and runs terminal cleanup.
- `KeyMap::bind` panics on a duplicate chord. Release events are ignored; press and repeat both resolve.
- Render hints with `keybindings(route)`. `App` merges page hints and global hints into one footer line. With no hints, the page gets the full frame area.
- Replace the footer with `App::set_hint_renderer` when the app needs custom layout or styling; `hint_line` exposes the default spans.

`Page::poll` runs after a `Redraw` request and before the next frame. Use it for
async completion effects, not for a frame tick:

```rust
fn poll(&mut self, ctx: &Services, _route: &Route) -> PageEvent<Route> {
    if self.waiting && ctx.catalog().snapshot().value().is_some() {
        self.waiting = false;
        return PageEvent::Navigate(NavAction::Push(Route::Details));
    }
    PageEvent::Ignored
}
```

- `poll` is not called for key-driven changes.
- Keep it cheap and idempotent; guard follow-up work with page state or a snapshot check.
- Return `Some(NavAction)` to navigate, or `None` to stay put.
- Each redraw polls the active page once and applies at most one navigation action. A newly pushed page is not polled again in the same redraw; use its `init`/`resume` hooks or wait for the next redraw.
- Do not request a redraw unconditionally from `poll`; start work that will request one when it completes.
- Only the active page is polled. Paused pages catch up in `resume` or when they become active again.

`Page` and `Router` are generic over the route type and default to
`C::Route`. A page that belongs to a section can use a section-local route:

```rust
impl Page<Services, AccountRoute> for SkinsPage {
    fn on_key(
        &mut self,
        ctx: &Services,
        route: &AccountRoute,
        key: KeyEvent,
    ) -> PageEvent<AccountRoute> {
        // ...
    }
}
```

Global keys return `AppFlow`:

```rust
app.bind_global(KeyChord::ctrl('q'), KeyHint::new("Ctrl+Q", "quit"), |_| {
    AppFlow::Exit
});
```

Keep actions local to the page that handles them. Building one app-wide action enum and a central `match` recreates the pattern ratail is meant to replace.

## Navigation and lifecycle

`NavAction` has `Push(route)`, `Pop`, `Replace(route)`, and `Reset(route)`.

- `Navigator::new` creates the root page, then calls `init` and `resume`.
- `Push` pauses the current page, creates the new page, then calls `init` and `resume`.
- `Pop` does nothing at the root. Otherwise it pauses and disposes the removed page, then resumes the new top page.
- `Replace` pauses and disposes the current page, then creates the new page and calls `init` and `resume`.
- `Reset` disposes every page, then creates the new root and calls `init` and `resume`.

Each lifecycle method receives the page's route. `init` runs on every page creation, not once per route type. Put repeatable setup there. Use `resume` for work that should run whenever a page becomes visible again.

## Nested navigation

Keep a section's routes in their own `Navigator<C, SectionRoute, SectionRouter>`
instead of adding a `Screen`/`Mode` enum to a large page:

```rust
struct AccountsShell {
    nav: Navigator<Services, AccountRoute, AccountRouter>,
}

impl AccountsShell {
    fn new(ctx: &Services) -> Self {
        Self {
            nav: Navigator::new(AccountRouter, AccountRoute::List, ctx),
        }
    }
}
```

Delegate keys, rendering, hints, and lifecycle to the nested navigator with its
built-in forwarding helpers:

```rust
if self.nav.handle_key(ctx, key) {
    return PageEvent::Handled;
}
```

Use `self.nav.render(ctx, frame, area)`, `self.nav.keybindings()`,
`self.nav.poll_current(ctx)`, `self.nav.resume_current(ctx)`,
`self.nav.pause_current(ctx)`, and `self.nav.dispose_all(ctx)` in the outer
shell's `Page` implementation. Return `Ignored` from the sub-page when it is at
its root and wants the outer shell to handle the key, such as `Esc` moving focus
back to a sidebar.

## Callback-driven modals

Implement `WithModal<C, R>` and wrap the page in `ModalPage::new(page)` in your
`Router`. `ModalPage` owns the `ModalHost<C, Self, R>` and forwards `on_key`,
`render`, `keybindings`, and `dispose` automatically, so the page does not need
`Option<...>` fields, a separate `State` struct, or a `DeleteTarget` enum:

```rust
struct SkinsPage {
    account_id: u64,
}

impl SkinsPage {
    fn open_import(&mut self, modals: &mut ModalHost<Services, Self, AccountRoute>) {
        modals.open(FilePicker::png(), |page, _ctx, modals, path| {
            modals.open(TextPrompt::new("name", default_name(&path)), move |page, ctx, _, name| {
                ctx.skins().import(page.account_id, name, path);
            });
        });
    }

    fn confirm_delete(&mut self, modals: &mut ModalHost<Services, Self, AccountRoute>) {
        modals.open(Confirm::new("Delete?"), |page, ctx, _, ()| {
            ctx.accounts().remove(page.account_id);
            NavAction::Pop
        });
    }
}
```

`Modal::on_key` returns `ModalOutcome::Completed(value)` to run the callback,
`Cancelled` to close without running it, `Handled` to consume the key, or
`Ignored` to let the page handle it. Completion callbacks can return `()`,
`NavAction<R>`, or `PageEvent<R>`. If a page embeds `ModalHost` manually instead
of using `ModalPage`, call `modals.dispatch_key(&mut state, ctx, key)` at the
top of `on_key`. `Modal::poll` defaults to ignoring polls; override it when the
modal owns async work, and `ModalPage` will poll the top modal before the page.

## Runtime behavior

- `App::run` draws first, then waits for a terminal event or `Redraw::requested()`. A redraw polls the active page before the next draw.
- `Event::Key`, `Event::Mouse` (inside the body area; call `App::enable_mouse` for capture), and `Event::Paste` are normalized into `InputEvent` and routed through `Page::on_input` / `Navigator::handle_input` / `Modal::on_input`. `App` filters key releases and pointer motion noise and tracks double clicks globally.
- For immediate-mode hit testing, store a `HitMap<T>` (cleared and populated in `render`, queried in `on_input` with `hit_mouse` / `hit_mouse_copied`).
- `ModalPage` blocks all input from reaching the underlying page whenever a modal is active.
- Pages and rendering are synchronous, so `Page::on_input` cannot await. Spawn work through a `Task`.
- For animation or timers, run a task that calls `Redraw::trigger`. There is no configured frame interval.

## Common mistakes

- Using `Task::new()` when automatic repaints are expected.
- Calling `spawn_once` outside a tokio runtime.
- Assuming `Pop` can leave the root, or that `init` runs only once.
- Putting large non-`Copy` payloads in a `KeyMap` action enum.
- Repeating global shortcuts in every page's hints; `App` already merges them.
- Adding a global `Action` channel instead of using `Task` and `PageEvent`.
- Letting `Services` grow into a bag of unrelated tasks; move each one into the domain service that owns the request.
- Hand-maintaining a `Screen`/`Mode` enum when a nested `Navigator` can own the section's route stack.
- Putting async completion logic in `render` or in a service; move it to `Page::poll`.
- Calling `Redraw::trigger` unconditionally from `poll`, which creates a busy loop.
- Storing popups as `Option` fields and matching `PopupEvent` in `on_key`; open them through `ModalHost` and put the follow-up in the completion callback.
- Wrapping a modal-heavy page manually instead of using `ModalPage<C, P, R>` (`WithModal`), or forgetting that a modal completion callback can return `NavAction<R>` directly.
