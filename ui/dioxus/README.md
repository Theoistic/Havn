# havn-ui-dioxus

The Havn web UI, drawn with Dioxus. This is the only crate in the workspace
that depends on Dioxus.

## The rule

This crate **draws and forwards. It decides nothing.**

- What is on screen is decided in `havn-ui-core`. `Ui::frame()` returns a
  `kit::Frame`, which is plain data: a table with these rows, a button with
  this label that carries this action. `FrameView` draws it. There is one
  small drawing function for each kind of thing in `kit` (`src/draw/`), and
  every screen is drawn by the same ones.
- What a click means is decided there too. A control carries its `Action`;
  this crate hands it to `Ui::dispatch` and sends on whatever commands come
  out.
- How it looks is in `ui/web/havn.css`. This crate only sets class names and
  data attributes, so the stylesheet moves unchanged to another framework.

If a function here grows an `if` about the product's data, rather than about
drawing, that logic belongs in `havn-ui-core` with a test. Moving to another
UI framework then means rewriting this crate's drawing of some twenty kinds
of block, and nothing else.

What this crate does own:

| File | What it is |
|---|---|
| `src/draw/` | One function per kind of thing in `kit`. |
| `src/runtime.rs` | The loop: action in, commands to the backend, time passes, events back. No browser, no Dioxus. |
| `src/browser.rs` | The address bar, the real clock, the browser's time zone. Does nothing outside a browser. |
| `src/plot.rs` | Chart geometry as plain functions, with tests. |
| `src/demo.rs` | The demo panel. |
| `src/lib.rs` | `App`: wires the above together. |

The only state kept in a component is which point of a chart the pointer is
over, and whether the demo panel is open. Everything else is in `Ui`.

## Running it

```
cargo xtask ui
```

serves the UI at `http://localhost:8642`, on the simulated cluster of
`havn-ui-demo`. That lives in the browser tab, starts again on reload, and
has the Demo panel. A reload builds what changed. Every address is a page
(`/apps/shop/logs`), Back and Forward work, and a reload stays on the page.
`Ctrl K` opens search, `Esc` closes search or cancels the question that is
open.

Served by `havn server`, the UI runs on that server, through
`havn-ui-http`, or on the simulated cluster with `?demo` in the address.
The choice is made once, at load, in `browser::server`: the server marks
the pages it serves with `<meta name="havn-backend" content="server">`.

`cargo xtask` compiles this crate to WebAssembly and has `wasm-bindgen`,
as a library, write the script that starts it. `index.html` is the page
around the two. The Dioxus CLI is not needed.

## The demo panel

The dashed purple **Demo** button in the bottom-left corner is not part of
Havn. It is how to see what the UI does when things happen that you cannot
cause by clicking:

- **Make something happen**: a server stops reporting, the connection is
  lost, the session ends, a colleague pushes or deletes an app, the next
  deploy fails in a chosen way. The list comes from `Scenario::menu()` in
  `havn-ui-demo`, so every area's switches show up here by themselves.
- **Cluster time**: paused, real time, 10× or 60×. A deploy takes about half
  a minute of cluster time; 10× is a good speed for watching one. While
  paused nothing happens and requests are not answered.
- **Start over**: with the seeded cluster (`torshavn-prod`, three servers, a
  dozen apps) or as a first run (one server, nothing on it). You stay on the
  page you are on.

## Checks

```
cargo test -p havn-ui-dioxus
cargo clippy -p havn-ui-dioxus --all-targets -- -D warnings
cargo clippy -p havn-ui-dioxus --target wasm32-unknown-unknown -- -D warnings
```

The tests run natively, without a browser: `tests/render.rs` draws frames to
HTML and checks that everything a person could read or use in the frame is
in it, for the seeded screens, a question, search, a first run, and a page
holding one of every kind of block, cell and field. They do not check how it
looks; that takes a browser.
