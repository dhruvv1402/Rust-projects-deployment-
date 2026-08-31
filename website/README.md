# Rust systems portfolio site

A single static page showcasing three Rust projects, where every demo runs the
actual crate source compiled to WebAssembly rather than a JavaScript
reimplementation.

| Project | Live demo on the page |
| --- | --- |
| [Blockchain-RUST](https://github.com/dhruvv1402/Blockchain-RUST) | Queue transactions and mine a block with an adjustable difficulty target; tamper with a sealed block and watch validation catch it |
| [Redis-Client-RUST](https://github.com/dhruvv1402/Redis-Client-RUST) | Encode Redis commands to RESP wire bytes and decode frames, including partial and malformed ones |
| [RUSTY-CLI](https://github.com/dhruvv1402/RUSTY-CLI) | Watch the sum-of-squares result cross `u32::MAX` and stay exact in a checked `u64`, and count primes |

## Running it

The page needs to be served over HTTP for the streaming WebAssembly load, but it
also carries a base64 copy of the module, so opening `index.html` straight from
disk works too.

```bash
./serve.sh              # http://localhost:8080
# or any static server
python -m http.server 8080
npx serve .
```

## Deploying to GitHub Pages

Push this directory to a repository and turn Pages on for the branch root. The
`.nojekyll` file is already present, which stops Jekyll from stripping paths.
Nothing needs building at deploy time — the compiled `.wasm` is committed.

## Rebuilding the WebAssembly

Only needed after changing one of the three Rust crates.

```bash
rustup target add wasm32-unknown-unknown
./build.sh
```

That compiles `wasm/`, copies the module to `assets/rust-demos.wasm`, and
regenerates the base64 fallback in `assets/wasm-inline.js`. The build is
reproducible: running it without source changes leaves both files byte-identical.

Cargo builds proc-macro and build-script crates for the **host** even though the
output targets wasm32, so a working host toolchain is still required. On Windows
without the Visual Studio Build Tools and Windows SDK, MSVC linking fails; point
the script at the GNU toolchain instead:

```bash
rustup toolchain install stable-x86_64-pc-windows-gnu
RUST_TOOLCHAIN=stable-x86_64-pc-windows-gnu ./build.sh
```

Run that from a shell where MinGW is on `PATH`. Note that in Git Bash, `link`
resolves to GNU coreutils and shadows MSVC's `link.exe`, which produces a
confusing `link: extra operand` error — the GNU toolchain sidesteps it entirely
by using `gcc` as the linker driver.

## How the WebAssembly bridge works

`wasm/` is a small crate that depends on the three projects as ordinary path
dependencies, each built with its native-only features disabled:

```toml
blockchain-rust   = { path = "../../blockchain-rust",   default-features = false }
redis-client-rust = { path = "../../redis-client-rust", default-features = false }
rusty-cli         = { path = "../../rusty-cli",         default-features = false }
```

Turning off default features is what makes them compile for
`wasm32-unknown-unknown`: it drops Tokio and sockets from the Redis client,
Rayon from the CLI, and the system clock from the blockchain. Each crate was
structured so its core logic carries no I/O, which is why this works at all.

There is no `wasm-bindgen` and no build toolchain beyond `cargo`. The module
exports four functions and takes JSON:

```text
alloc(len)          -> ptr     reserve a buffer for the request
dispatch(ptr, len)  -> ptr     run it; the result is length-prefixed JSON
free_result(ptr)               release the response
dealloc(ptr, len)              release the request
```

A response buffer is a little-endian `u32` byte length followed by that many
bytes of UTF-8 JSON. That keeps the JavaScript glue to roughly thirty lines
(`Rust.call` in `assets/app.js`) and the module to 258 KB with no imports at
all — it needs nothing from the host beyond memory.

Mining is the one operation that could block the page, so the blockchain
exposes a bounded search: `bc_mine_step` runs a fixed number of attempts and
returns whether it found a hash. The page calls it in bursts across animation
frames, so the nonce counter updates smoothly instead of freezing the tab.

## Files

| Path | Purpose |
| --- | --- |
| `index.html` | The page |
| `assets/styles.css` | Styles, dark and light |
| `assets/app.js` | WebAssembly loader and the three demos |
| `assets/fx.js` | Presentation only — backdrop, boot log, reveals, shortcuts |
| `assets/rust-demos.wasm` | Compiled module |
| `assets/wasm-inline.js` | Base64 copy, used when `fetch` is unavailable |
| `wasm/` | Rust source for the bridge |
| `build.sh` | Rebuilds the module and the fallback |

`app.js` and `fx.js` are kept apart on purpose: `app.js` owns everything the
page actually claims — every number on it comes back from WebAssembly — while
`fx.js` computes nothing and only animates. If `fx.js` were deleted the page
would lose its polish and keep all of its meaning.

## The chrome around the demos

- A **cargo build log** types itself out in the hero. The crate versions in it
  are the real ones; the timing line underneath is measured at runtime by
  `app.js`, not written into the script.
- The **backdrop** is three slowly turning Rust gears, an engineering grid and
  a canvas of drifting hex digits, some of which settle onto runs of leading
  zeros — the same thing the miner in the first demo is hunting for.
- An **architecture diagram** in *The bridge* section animates JSON travelling
  from each crate through `dispatch` and back to the page.
- Blocks in the chain view are joined by a **link with a pulse running down
  it**, in the direction `previous_hash` points.

Keyboard: <kbd>T</kbd> toggles the theme, <kbd>1</kbd>–<kbd>4</kbd> jump to a
section.

## Notes

- The page has no dependencies, no build step and no analytics.
- It respects `prefers-color-scheme` and remembers a manual theme choice in
  `localStorage`, degrading quietly when storage is unavailable.
- `prefers-reduced-motion` stands the whole page down: no drifting, turning,
  sweeping or revealing, and the backdrop canvas never starts.
- If the WebAssembly module fails to load, the page still renders and says so
  rather than showing dead controls.
- No animation is load-bearing. Content is never left hidden behind one that
  fails to run — the scroll reveals fall back to showing everything if the
  `IntersectionObserver` never reports in.
