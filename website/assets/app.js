/* ============================================================
   Drives the three live demos.

   Everything computational here is a call into WebAssembly built
   from the three Rust crates. This file only marshals JSON and
   draws the result.
   ============================================================ */

(() => {
  'use strict';

  const $  = (sel, root = document) => root.querySelector(sel);
  const $$ = (sel, root = document) => [...root.querySelectorAll(sel)];

  // ───────────────────────── wasm bridge ─────────────────────────

  const Rust = {
    exports: null,
    encoder: new TextEncoder(),
    decoder: new TextDecoder(),

    /** Sends a JSON request through the single `dispatch` entry point. */
    call(request) {
      const ex = this.exports;
      if (!ex) throw new Error('the Rust runtime is not loaded');

      const payload = this.encoder.encode(JSON.stringify(request));
      const inPtr = ex.alloc(payload.length);

      // A wasm memory can be reallocated by any call that grows the heap, so
      // the view is created fresh each time rather than cached.
      new Uint8Array(ex.memory.buffer, inPtr, payload.length).set(payload);

      let outPtr = 0;
      try {
        outPtr = ex.dispatch(inPtr, payload.length);
        const len = new DataView(ex.memory.buffer).getUint32(outPtr, true);
        const json = this.decoder.decode(
          new Uint8Array(ex.memory.buffer, outPtr + 4, len)
        );
        return JSON.parse(json);
      } finally {
        ex.dealloc(inPtr, payload.length);
        if (outPtr) ex.free_result(outPtr);
      }
    },
  };

  /**
   * Loads the module, preferring a streaming fetch and falling back to the
   * base64 copy in wasm-inline.js. The fallback is what lets the page work when
   * opened straight from disk, where fetch() is blocked by the file:// origin.
   */
  async function loadRuntime() {
    try {
      const response = await fetch('assets/rust-demos.wasm');
      if (!response.ok) throw new Error(`HTTP ${response.status}`);
      const { instance } = await WebAssembly.instantiateStreaming(response, {});
      return { instance, source: 'fetch' };
    } catch (_) {
      if (typeof window.RUST_DEMOS_WASM_BASE64 !== 'string') throw new Error('no embedded module');
      const binary = Uint8Array.from(atob(window.RUST_DEMOS_WASM_BASE64), c => c.charCodeAt(0));
      const { instance } = await WebAssembly.instantiate(binary, {});
      return { instance, source: 'embedded' };
    }
  }

  // ─────────────────────────── helpers ───────────────────────────

  const fmt = new Intl.NumberFormat('en-US');
  const num = n => fmt.format(n);

  /** Highlights the leading zeros that constitute the proof of work. */
  function markZeros(hash) {
    const match = /^0+/.exec(hash);
    if (!match) return escapeHtml(hash);
    return `<span class="zeros">${match[0]}</span>${escapeHtml(hash.slice(match[0].length))}`;
  }

  function escapeHtml(s) {
    return String(s).replace(/[&<>"']/g, c => (
      { '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]
    ));
  }

  // ═══════════════════════ blockchain demo ═══════════════════════

  const Chain = {
    state: null,
    mining: false,

    els: {},

    init() {
      this.els = {
        difficulty:    $('#chain-difficulty'),
        difficultyOut: $('#chain-difficulty-out'),
        from:    $('#tx-from'),
        to:      $('#tx-to'),
        amount:  $('#tx-amount'),
        txError: $('#tx-error'),
        addTx:   $('#btn-add-tx'),
        mine:    $('#btn-mine'),
        tamper:  $('#btn-tamper'),
        reset:   $('#btn-reset'),
        panel:   $('#mining-panel'),
        attempts:$('#mine-attempts'),
        rate:    $('#mine-rate'),
        target:  $('#mine-target'),
        liveHash:$('#mine-hash'),
        status:  $('#chain-status'),
        view:    $('#chain-view'),
        balances:$('#chain-balances'),
      };

      this.els.difficulty.addEventListener('input', () => {
        this.els.difficultyOut.textContent = this.els.difficulty.value;
        this.showTarget();
      });
      this.els.reset.addEventListener('click', () => this.reset());
      this.els.addTx.addEventListener('click', () => this.addTransaction());
      this.els.mine.addEventListener('click', () => this.mine());
      this.els.tamper.addEventListener('click', () => this.tamper());

      // Enter in any transaction field queues it.
      [this.els.from, this.els.to, this.els.amount].forEach(el =>
        el.addEventListener('keydown', e => { if (e.key === 'Enter') this.addTransaction(); })
      );

      this.showTarget();
      this.reset();
    },

    /** Spells out the prefix the nonce search has to produce. */
    showTarget() {
      this.els.target.textContent = '0'.repeat(Number(this.els.difficulty.value));
    },

    reset() {
      const difficulty = Number(this.els.difficulty.value);
      const res = Rust.call({
        op: 'bc_new',
        difficulty,
        timestamp: Math.floor(Date.now() / 1000),
      });
      this.state = res;
      this.showError(null);
      this.render();
      this.setStatus(
        `Genesis block mined at difficulty ${difficulty}. Queue a transaction, then mine.`
      );
    },

    showError(message) {
      const el = this.els.txError;
      el.hidden = !message;
      el.textContent = message || '';
    },

    addTransaction() {
      if (this.mining) return;
      const res = Rust.call({
        op: 'bc_add_tx',
        chain: this.state.chain,
        sender: this.els.from.value,
        recipient: this.els.to.value,
        amount: Number(this.els.amount.value),
      });

      // The crate validates transactions on construction; surface its message.
      if (!res.ok) { this.showError(res.error); return; }

      this.showError(null);
      this.state = res;
      this.render();
      this.setStatus(`${res.info.pending} transaction(s) waiting to be sealed.`);
    },

    mine() {
      if (this.mining) return;
      if (this.state.info.pending === 0) {
        this.setStatus('Nothing to mine — queue a transaction first.');
        return;
      }

      const difficulty = Number(this.els.difficulty.value);
      const begin = Rust.call({
        op: 'bc_mine_begin',
        chain: this.state.chain,
        timestamp: Math.floor(Date.now() / 1000),
      });
      if (!begin.ok) { this.setStatus(begin.error); return; }

      this.mining = true;
      this.setBusy(true);
      this.showTarget();
      this.els.panel.hidden = false;

      let block = begin.block;
      let attempts = 0;
      const started = performance.now();

      // The search runs in bounded bursts with a frame between them, so the
      // page keeps painting while the nonce hunt is under way.
      const step = () => {
        const res = Rust.call({
          op: 'bc_mine_step',
          block,
          difficulty,
          max_attempts: 6000,
        });

        block = res.block;
        attempts += res.attempts;

        const soFar = performance.now() - started;
        this.els.attempts.textContent = num(attempts);
        this.els.rate.textContent = soFar > 0
          ? num(Math.round(attempts / (soFar / 1000)))
          : '0';
        this.els.liveHash.innerHTML = markZeros(block.hash);

        if (res.found) {
          const elapsed = performance.now() - started;
          const committed = Rust.call({
            op: 'bc_mine_commit',
            chain: this.state.chain,
            block,
          });
          this.state = committed;
          this.mining = false;
          this.setBusy(false);
          this.els.panel.hidden = true;
          this.render();
          this.setStatus(
            `Block ${block.index} sealed — ${num(attempts)} hashes in ${elapsed.toFixed(0)}ms ` +
            `(nonce ${num(block.nonce)}).`,
            'valid'
          );
          return;
        }
        requestAnimationFrame(step);
      };

      requestAnimationFrame(step);
    },

    tamper() {
      if (this.mining) return;
      if (this.state.chain.chain.length < 2) {
        this.setStatus('Mine a block first, then there is something to tamper with.');
        return;
      }
      const res = Rust.call({
        op: 'bc_tamper',
        chain: this.state.chain,
        block_index: 1,
        amount: 9999,
      });
      if (!res.ok) { this.setStatus(res.error); return; }

      this.state = res;
      this.render();

      const check = Rust.call({ op: 'bc_validate', chain: this.state.chain });
      this.setStatus(
        check.valid
          ? 'Chain still reports valid, which would be a bug.'
          : `Detected — ${check.error}`,
        check.valid ? 'valid' : 'invalid'
      );
    },

    setBusy(busy) {
      [this.els.addTx, this.els.mine, this.els.tamper, this.els.reset].forEach(b => {
        b.disabled = busy;
      });
    },

    setStatus(text, kind = '') {
      this.els.status.className = `chain-status ${kind}`;
      this.els.status.textContent = text;
    },

    render() {
      const chain = this.state.chain;
      const validity = Rust.call({ op: 'bc_validate', chain });

      this.els.view.innerHTML = chain.chain.map(block => {
        const genesis = block.index === 0;
        const txs = block.transactions.length
          ? block.transactions.map(tx =>
              `<div class="block-tx">${escapeHtml(tx.sender)} → ${escapeHtml(tx.recipient)} ` +
              `<span class="amt">${tx.amount.toFixed(2)}</span></div>`
            ).join('')
          : '<div class="block-empty">no transactions</div>';

        // Flag the block validation actually objected to.
        const broken = !validity.valid && validity.error &&
                       validity.error.includes(`block ${block.index} `);

        return `
          <article class="block-card ${genesis ? 'genesis' : ''} ${broken ? 'broken' : ''}">
            <div class="block-top">
              <span class="block-index">${genesis ? 'GENESIS' : `BLOCK ${block.index}`}</span>
              <span class="block-nonce">nonce ${num(block.nonce)}</span>
            </div>
            <dl>
              <div class="block-field"><dt>hash</dt><dd>${markZeros(block.hash)}</dd></div>
              <div class="block-field"><dt>prev</dt><dd>${markZeros(block.previous_hash)}</dd></div>
            </dl>
            <div class="block-txs">${txs}</div>
          </article>`;
      }).join('');

      const balances = Object.entries(this.state.balances || {});
      this.els.balances.innerHTML = balances.length
        ? balances.map(([name, amount]) =>
            `<span class="balance-chip">${escapeHtml(name)} ` +
            `<span class="${amount >= 0 ? 'pos' : 'neg'}">${amount >= 0 ? '+' : ''}${amount.toFixed(2)}</span></span>`
          ).join('')
        : '';
    },
  };

  // ═════════════════════════ resp demo ═══════════════════════════

  const Resp = {
    init() {
      const cmd   = $('#resp-cmd');
      const frame = $('#resp-frame');

      const renderCommand = () => {
        const args = cmd.value.trim().split(/\s+/).filter(Boolean);
        const wire = $('#resp-wire');
        const lines = $('#resp-wire-lines');

        if (!args.length) {
          wire.innerHTML = '<span class="crlf">enter a command</span>';
          lines.innerHTML = '';
          return;
        }

        const res = Rust.call({ op: 'resp_encode', args });
        if (!res.ok) { wire.textContent = res.error; lines.innerHTML = ''; return; }

        // Restart the reveal so the bytes sweep in each time.
        wire.classList.remove('streaming');
        void wire.offsetWidth;
        wire.innerHTML = colourWire(res.escaped);
        wire.classList.add('streaming');

        lines.innerHTML = res.lines.map((line, i) => {
          const header = /^[*$]/.test(line);
          return `<div class="wire-line ${header ? 'hdr' : ''}" style="--i:${i}">` +
                 `${escapeHtml(line)}</div>`;
        }).join('');
      };

      const renderFrame = () => {
        const res = Rust.call({ op: 'resp_decode', input: frame.value });
        const status = $('#resp-status');
        const tree = $('#resp-tree');

        if (!res.ok) {
          status.className = 'decode-status invalid';
          status.textContent = res.error;
          tree.innerHTML = '';
          return;
        }

        status.className = `decode-status ${res.status}`;

        if (res.status === 'complete') {
          status.textContent =
            `complete · ${res.type} · consumed ${res.used} of ${res.total} bytes`;
          tree.innerHTML = renderTree(res.tree);
        } else if (res.status === 'incomplete') {
          status.textContent = `incomplete · ${res.message}`;
          tree.innerHTML =
            '<div class="tree-row"><span class="tree-kind">decoder</span>' +
            '<span class="tree-val nil">Ok(None) — a valid prefix, waiting for more bytes</span></div>';
        } else {
          status.textContent = `invalid · ${res.message}`;
          tree.innerHTML = '';
        }
      };

      cmd.addEventListener('input', renderCommand);
      frame.addEventListener('input', renderFrame);

      $$('#cmd-presets button').forEach(b =>
        b.addEventListener('click', () => { cmd.value = b.dataset.cmd; renderCommand(); })
      );
      $$('#frame-presets button').forEach(b =>
        b.addEventListener('click', () => { frame.value = b.dataset.frame; renderFrame(); })
      );

      renderCommand();
      renderFrame();
    },
  };

  /** Colours type markers, length headers and CRLF in an escaped wire dump. */
  function colourWire(escaped) {
    return escapeHtml(escaped)
      .replace(/\\r\\n/g, '<span class="crlf">\\r\\n</span>')
      .replace(/([*$%~&gt;!=,#(:_-])(\d+)/g,
               '<span class="marker">$1</span><span class="len">$2</span>');
  }

  function renderTree(node) {
    if (!node) return '';
    const row = (kind, value, cls = '') =>
      `<div class="tree-row"><span class="tree-kind">${kind}</span>` +
      `<span class="tree-val ${cls}">${value}</span></div>`;

    switch (node.kind) {
      case 'simple':  return row('simple', escapeHtml(node.value), 'str');
      case 'error':   return row('error', escapeHtml(node.value), 'err');
      case 'integer': return row('integer', escapeHtml(node.value), 'num');
      case 'double':  return row('double', escapeHtml(node.value), 'num');
      case 'bignum':  return row('big number', escapeHtml(node.value), 'num');
      case 'boolean': return row('boolean', String(node.value), 'bool');
      case 'null':    return row('null', '(nil)', 'nil');
      case 'bulk':
        return row('bulk', `"${escapeHtml(node.value)}" <span class="tree-kind">${node.bytes}B</span>`, 'str');
      case 'verbatim':
        return row(`verbatim:${escapeHtml(node.format)}`, escapeHtml(node.value), 'str');
      case 'array': case 'set': case 'push':
        return row(node.kind, `${node.items.length} item(s)`) +
          `<div class="tree-node">${node.items.map(renderTree).join('')}</div>`;
      case 'map':
        return row('map', `${node.items.length} pair(s)`) +
          `<div class="tree-node">${node.items.map(p =>
            renderTree(p.key) + `<div class="tree-node">${renderTree(p.value)}</div>`
          ).join('')}</div>`;
      default:
        return row('?', escapeHtml(JSON.stringify(node)));
    }
  }

  // ═════════════════════════ cli demo ════════════════════════════

  const U32_MAX = 4294967295;

  const Cli = {
    init() {
      const slider = $('#sq-n');
      const out    = $('#sq-n-out');

      const renderSquares = () => {
        const n = Number(slider.value);
        out.textContent = num(n);

        const res = Rust.call({ op: 'sum_of_squares', n });
        const card = $('#sq-result');
        const note = $('#overflow-note');

        if (res.overflow) {
          card.className = 'result-card error';
          $('#sq-value').textContent = res.error;
          $('#sq-meta').textContent = '';
          note.hidden = false;
          const fill = $('#u32-fill');
          fill.style.width = '100%';
          fill.classList.add('over');
          return;
        }

        const value = BigInt(res.value);
        card.className = `result-card ${res.exceeds_u32 ? 'over' : ''}`;
        $('#sq-value').textContent = num(value);
        $('#sq-meta').textContent = res.exceeds_u32
          ? `${(Number(value) / U32_MAX).toFixed(2)}× larger than u32::MAX — held exactly in a checked u64`
          : `fits in u32 (${((Number(value) / U32_MAX) * 100).toFixed(1)}% of its range)`;

        note.hidden = !res.exceeds_u32;

        // The marker sits at 53.6%, so scale so u32::MAX lands there.
        const ratio = Number(value) / U32_MAX;
        const fill = $('#u32-fill');
        fill.style.width = `${Math.min(100, ratio * 53.6)}%`;
        fill.classList.toggle('over', Boolean(res.exceeds_u32));
      };

      slider.addEventListener('input', renderSquares);
      renderSquares();

      $('#btn-extreme').addEventListener('click', () => {
        const res = Rust.call({ op: 'sum_of_squares', n: 4294967295 });
        $('#extreme-result').textContent = res.overflow
          ? `${res.error} — returned as a value, not a panic`
          : `computed ${res.value}`;
      });

      // Prime counting
      const limit = $('#prime-limit');
      const limitOut = $('#prime-limit-out');
      limit.addEventListener('input', () => { limitOut.textContent = num(Number(limit.value)); });
      limitOut.textContent = num(Number(limit.value));

      $('#btn-primes').addEventListener('click', () => {
        const button = $('#btn-primes');
        const value = Number(limit.value);
        button.disabled = true;
        button.textContent = 'Counting…';

        // Yield one frame so the disabled state paints before the work starts.
        requestAnimationFrame(() => setTimeout(() => {
          const started = performance.now();
          const res = Rust.call({ op: 'count_primes', limit: value });
          const elapsed = performance.now() - started;

          $('#prime-result').className = 'result-card';
          $('#prime-value').textContent = `${num(res.count)} primes`;
          $('#prime-meta').textContent =
            `below ${num(res.limit)} · ${elapsed.toFixed(elapsed < 10 ? 1 : 0)}ms in ` +
            `WebAssembly, single-threaded · native builds split this across every core with Rayon`;

          button.disabled = false;
          button.textContent = 'Count primes';
        }, 0));
      });
    },
  };

  // ═══════════════════════════ chrome ════════════════════════════

  function initTheme() {
    const root = document.documentElement;
    const toggle = $('#theme-toggle');
    const icon = $('[data-theme-icon]');

    let stored = null;
    try { stored = localStorage.getItem('theme'); } catch (_) { /* private mode */ }

    const system = window.matchMedia('(prefers-color-scheme: light)').matches ? 'light' : 'dark';
    const apply = theme => {
      root.dataset.theme = theme;
      icon.textContent = theme === 'dark' ? '☾' : '☀';
      toggle.setAttribute('aria-label',
        `Switch to ${theme === 'dark' ? 'light' : 'dark'} theme`);
      // assets/fx.js repaints the hex backdrop for the new palette.
      dispatchEvent(new CustomEvent('themechange', { detail: theme }));
    };

    apply(stored || system);

    toggle.addEventListener('click', () => {
      const next = root.dataset.theme === 'dark' ? 'light' : 'dark';
      apply(next);
      try { localStorage.setItem('theme', next); } catch (_) { /* ignore */ }
    });
  }

  function initNavHighlight() {
    const links = $$('.topnav a');
    const sections = links
      .map(a => document.getElementById(a.getAttribute('href').slice(1)))
      .filter(Boolean);
    if (!sections.length || !('IntersectionObserver' in window)) return;

    const observer = new IntersectionObserver(entries => {
      entries.forEach(entry => {
        if (!entry.isIntersecting) return;
        links.forEach(a =>
          a.classList.toggle('active', a.getAttribute('href') === `#${entry.target.id}`)
        );
      });
    }, { rootMargin: '-45% 0px -50% 0px' });

    sections.forEach(s => observer.observe(s));
  }

  function animateStats() {
    if (!('IntersectionObserver' in window) ||
        window.matchMedia('(prefers-reduced-motion: reduce)').matches) return;

    const observer = new IntersectionObserver(entries => {
      entries.forEach(entry => {
        if (!entry.isIntersecting) return;
        const el = entry.target;
        observer.unobserve(el);

        const target = Number(el.dataset.countTo);
        const duration = 750;
        const started = performance.now();

        const tick = now => {
          const progress = Math.min(1, (now - started) / duration);
          // Ease out so it settles rather than stopping dead.
          el.textContent = Math.round(target * (1 - Math.pow(1 - progress, 3)));
          if (progress < 1) requestAnimationFrame(tick);
        };
        requestAnimationFrame(tick);
      });
    }, { threshold: 0.5 });

    $$('[data-count-to]').forEach(el => observer.observe(el));
  }

  function setStatus(kind, text) {
    const box = $('#wasm-status');
    box.className = `wasm-status ${kind}`;
    $('[data-status-text]', box).textContent = text;
  }

  // ════════════════════════════ boot ═════════════════════════════

  async function boot() {
    initTheme();
    initNavHighlight();

    try {
      const started = performance.now();
      const { instance, source } = await loadRuntime();
      Rust.exports = instance.exports;
      const elapsed = performance.now() - started;

      Chain.init();
      Resp.init();
      Cli.init();
      animateStats();

      setStatus(
        'ready',
        `Rust runtime ready — 3 crates compiled to WebAssembly, loaded in ${elapsed.toFixed(0)}ms` +
        (source === 'embedded' ? ' (embedded copy)' : '')
      );
    } catch (error) {
      console.error('Could not start the Rust runtime:', error);
      setStatus('failed',
        'The WebAssembly module could not load. The demos below need it; the rest of the page still works.');
      $$('.demo button').forEach(b => { b.disabled = true; });
    }
  }

  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', boot);
  } else {
    boot();
  }
})();
