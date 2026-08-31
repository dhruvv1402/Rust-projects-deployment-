/* ============================================================
   Presentation only.

   Nothing in this file computes anything the page claims — the
   demos are driven entirely by app.js calling into WebAssembly.
   This is the chrome around them: the backdrop, the cargo boot
   log, scroll reveals and the small interactions.

   Every effect checks prefers-reduced-motion and stands down.
   ============================================================ */

(() => {
  'use strict';

  const $  = (sel, root = document) => root.querySelector(sel);
  const $$ = (sel, root = document) => [...root.querySelectorAll(sel)];

  const reduced = window.matchMedia('(prefers-reduced-motion: reduce)');
  const still = () => reduced.matches;

  // ═══════════════════════ scroll progress ═════════════════════

  function initScrollProgress() {
    const bar = $('.scroll-progress');
    const topbar = $('.topbar');
    if (!bar) return;

    let ticking = false;
    const update = () => {
      ticking = false;
      const max = document.documentElement.scrollHeight - window.innerHeight;
      const ratio = max > 0 ? Math.min(1, window.scrollY / max) : 0;
      bar.style.transform = `scaleX(${ratio})`;
      topbar.classList.toggle('stuck', window.scrollY > 8);
    };

    addEventListener('scroll', () => {
      if (ticking) return;
      ticking = true;
      requestAnimationFrame(update);
    }, { passive: true });

    update();
  }

  // ══════════════════════ hex digit field ══════════════════════
  /* Columns of hex digits drifting down behind the hero — the same
     alphabet the block hashes are printed in. A column occasionally
     lands on a run of leading zeros and lights up, which is exactly
     what the miner in the first demo is hunting for. */

  function initHexField() {
    const canvas = $('#hexfield');
    if (!canvas || still()) return;

    const ctx = canvas.getContext('2d', { alpha: true });
    if (!ctx) return;

    const GLYPHS = '0123456789abcdef';
    const SIZE = 13;          // font size in CSS pixels
    const STEP = 19;          // row height
    const TAIL = 11;          // glyphs drawn per column
    let cols = [];
    let w = 0, h = 0, dpr = 1;

    const palette = () => {
      const light = document.documentElement.dataset.theme === 'light';
      return light
        ? { base: '20,25,35', zero: '21,128,61', peak: 0.09 }
        : { base: '233,237,244', zero: '74,222,128', peak: 0.15 };
    };
    let ink = palette();

    function resize() {
      dpr = Math.min(2, window.devicePixelRatio || 1);
      w = canvas.clientWidth;
      h = canvas.clientHeight;
      canvas.width  = Math.round(w * dpr);
      canvas.height = Math.round(h * dpr);
      ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
      ctx.font = `${SIZE}px ui-monospace, "SF Mono", Menlo, Consolas, monospace`;
      ctx.textBaseline = 'top';

      // Roughly one column every 46px, jittered so it does not read as a grid.
      const count = Math.max(6, Math.round(w / 46));
      cols = Array.from({ length: count }, (_, i) => spawn(i, count, true));
    }

    function spawn(i, count, initial) {
      const zeros = Math.random() < 0.18 ? 2 + Math.floor(Math.random() * 3) : 0;
      return {
        x: Math.round((i + 0.5) * (w / count) + (Math.random() - 0.5) * 22),
        y: initial ? Math.random() * h : -STEP * TAIL,
        speed: 14 + Math.random() * 26,       // px per second
        zeros,                                 // leading zeros this column found
        chars: Array.from({ length: TAIL }, () => GLYPHS[(Math.random() * 16) | 0]),
      };
    }

    let last = 0, acc = 0, running = true;

    function frame(now) {
      if (!running) return;
      requestAnimationFrame(frame);

      const dt = last ? Math.min(0.05, (now - last) / 1000) : 0;
      last = now;

      // Re-roll a few glyphs on a slower clock so the field flickers
      // like a hash search rather than shimmering every frame.
      acc += dt;
      const reroll = acc > 0.07;
      if (reroll) acc = 0;

      ctx.clearRect(0, 0, w, h);

      for (let c = 0; c < cols.length; c++) {
        const col = cols[c];
        col.y += col.speed * dt;

        if (reroll && Math.random() < 0.55) {
          const at = col.zeros + ((Math.random() * (TAIL - col.zeros)) | 0);
          col.chars[at] = GLYPHS[(Math.random() * 16) | 0];
        }

        for (let r = 0; r < TAIL; r++) {
          const y = col.y - r * STEP;
          if (y < -STEP || y > h) continue;

          // Brightest at the head, fading up the tail.
          const alpha = ink.peak * (1 - r / TAIL);
          const isZero = r >= TAIL - col.zeros;
          ctx.fillStyle = `rgba(${isZero ? ink.zero : ink.base},${alpha.toFixed(3)})`;
          ctx.fillText(isZero ? '0' : col.chars[r], col.x, y);
        }

        if (col.y - TAIL * STEP > h) cols[c] = spawn(c, cols.length, false);
      }
    }

    const ro = new ResizeObserver(resize);
    ro.observe(canvas);
    resize();
    requestAnimationFrame(frame);

    // Stop entirely in a background tab; there is nothing to look at.
    document.addEventListener('visibilitychange', () => {
      if (document.hidden) {
        running = false;
      } else if (!running) {
        running = true;
        last = 0;
        requestAnimationFrame(frame);
      }
    });

    addEventListener('themechange', () => { ink = palette(); });
  }

  // ═════════════════════ cargo build boot log ══════════════════
  /* A replay of the command that produced assets/rust-demos.wasm.
     The versions are the crates' real ones; the timing line under it
     is measured by app.js at runtime, not written here. */

  const BOOT = [
    { type: true, html: '<span class="t-prompt">$</span> <span class="t-cmd">cargo build --release --target wasm32-unknown-unknown</span>' },
    { html: '   <span class="t-verb">Compiling</span> <span class="t-crate">blockchain-rust</span> <span class="t-dim">v0.2.0</span>' },
    { html: '   <span class="t-verb">Compiling</span> <span class="t-crate">redis-client-rust</span> <span class="t-dim">v0.2.0</span>' },
    { html: '   <span class="t-verb">Compiling</span> <span class="t-crate">rusty-cli</span> <span class="t-dim">v0.2.0</span>' },
    { html: '   <span class="t-verb">Compiling</span> <span class="t-crate">rust-demos-wasm</span> <span class="t-dim">v0.1.0</span>' },
    { html: '    <span class="t-verb">Finished</span> <span class="t-dim">release [optimized] target(s)</span>' },
    { html: '     <span class="t-verb">Running</span> <span class="t-dim">rust_demos_wasm.wasm</span>' },
  ];

  function initBootLog() {
    const term = $('#boot-term');
    const body = $('#boot-log');
    if (!term || !body) return;

    const done = () => term.classList.add('done');

    if (still()) {
      body.innerHTML = BOOT.map(l => `<span class="term-line">${l.html}</span>`).join('');
      done();
      return;
    }

    const caret = document.createElement('span');
    caret.className = 'caret';
    caret.setAttribute('aria-hidden', 'true');

    let i = 0;

    const nextLine = () => {
      if (i >= BOOT.length) { done(); caret.remove(); return; }
      const line = BOOT[i++];
      const el = document.createElement('span');
      el.className = 'term-line';
      body.append(el);

      if (!line.type) {
        el.innerHTML = line.html;
        body.append(caret);
        setTimeout(nextLine, 150 + Math.random() * 120);
        return;
      }

      // The command itself types; cargo's output does not.
      const plain = line.html.replace(/<[^>]+>/g, '');
      let n = 0;
      const tick = () => {
        n++;
        el.innerHTML = escapeHtml(plain.slice(0, n))
          .replace(/^\$/, '<span class="t-prompt">$</span>');
        body.append(caret);
        if (n < plain.length) setTimeout(tick, 16 + Math.random() * 22);
        else setTimeout(() => { el.innerHTML = line.html; nextLine(); }, 240);
      };
      tick();
    };

    nextLine();
  }

  function escapeHtml(s) {
    return String(s).replace(/[&<>"']/g, c => (
      { '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]
    ));
  }

  // ═════════════════════ hero headline reveal ══════════════════

  function initHeadline() {
    const h1 = $('.hero h1');
    if (!h1) return;

    const out = [];
    let index = 0;

    for (const node of [...h1.childNodes]) {
      if (node.nodeType === Node.TEXT_NODE) {
        const words = node.textContent.split(/(\s+)/);
        for (const part of words) {
          if (!part.trim()) { if (part) out.push(document.createTextNode(part)); continue; }
          const span = document.createElement('span');
          span.className = 'word';
          span.style.setProperty('--i', index++);
          span.textContent = part;
          out.push(span);
        }
      } else if (node.nodeName === 'BR') {
        out.push(node);
      } else {
        // The gradient span stays whole, so its gradient runs unbroken
        // across the phrase rather than restarting per word.
        node.classList.add('word');
        node.style.setProperty('--i', index++);
        out.push(node);
      }
    }

    h1.replaceChildren(...out);
    h1.classList.add('reveal-words');
  }

  // ═══════════════════════ scroll reveals ══════════════════════

  function initReveals() {
    const targets = $$('.reveal');
    if (!targets.length) return;

    if (still() || !('IntersectionObserver' in window)) {
      targets.forEach(el => el.classList.add('in'));
      return;
    }

    let delivered = false;

    const observer = new IntersectionObserver(entries => {
      delivered = true;
      for (const entry of entries) {
        if (!entry.isIntersecting) continue;
        entry.target.classList.add('in');
        observer.unobserve(entry.target);
      }
    }, { rootMargin: '0px 0px -12% 0px', threshold: 0.06 });

    for (const el of targets) {
      // Anything already on screen is shown without waiting for the
      // observer's first callback.
      if (el.getBoundingClientRect().top < innerHeight) el.classList.add('in');
      else observer.observe(el);
    }

    // The observer delivers an initial callback for everything it watches,
    // intersecting or not. If that never arrives it is not working, and
    // hiding the rest of the page behind it is not an acceptable failure —
    // so show everything. A callback that did arrive is trusted, and the
    // reveals below the fold keep waiting for their turn.
    setTimeout(() => {
      if (!delivered) targets.forEach(el => el.classList.add('in'));
    }, 3000);

    // Stagger anything explicitly marked as a group.
    $$('[data-stagger]').forEach(group => {
      [...group.children].forEach((child, i) => {
        if (child.classList.contains('reveal')) child.style.setProperty('--d', `${i * 70}ms`);
      });
    });
  }

  // ═══════════════════════ cursor spotlight ════════════════════

  function initSpotlight() {
    if (still() || !matchMedia('(hover: hover)').matches) return;

    const track = event => {
      const el = event.currentTarget;
      const rect = el.getBoundingClientRect();
      el.style.setProperty('--mx', `${((event.clientX - rect.left) / rect.width) * 100}%`);
      el.style.setProperty('--my', `${((event.clientY - rect.top) / rect.height) * 100}%`);
    };

    $$('.demo, .note, .stat').forEach(el =>
      el.addEventListener('pointermove', track, { passive: true })
    );
  }

  // ═══════════════════════ range track fill ════════════════════
  /* Paints the portion of every slider track left of the thumb,
     so the control reads as a value rather than a bare rail. */

  function initSliders() {
    const paint = el => {
      const min = Number(el.min || 0);
      const max = Number(el.max || 100);
      const pct = max > min ? ((Number(el.value) - min) / (max - min)) * 100 : 0;
      el.style.setProperty('--fill', pct.toFixed(2));
    };

    $$('input[type="range"]').forEach(el => {
      paint(el);
      el.addEventListener('input', () => paint(el));
    });
  }

  // ═════════════════════════ marquee ═══════════════════════════

  function initMarquee() {
    const track = $('.marquee-track');
    if (!track) return;
    // Duplicated once, so translateX(-50%) lands on an identical frame.
    track.append(...[...track.children].map(child => child.cloneNode(true)));
  }

  // ══════════════════════ architecture SVG ═════════════════════

  function initArch() {
    const svg = $('.arch svg');
    if (svg && still() && typeof svg.pauseAnimations === 'function') svg.pauseAnimations();
  }

  // ═══════════════════════════ ferris ══════════════════════════

  function initFerris() {
    const ferris = $('.ferris');
    if (!ferris || still() || !matchMedia('(hover: hover)').matches) return;

    const pupils = $$('.pupil', ferris);
    if (!pupils.length) return;

    addEventListener('pointermove', event => {
      const rect = ferris.getBoundingClientRect();
      if (!rect.width) return;
      const dx = event.clientX - (rect.left + rect.width / 2);
      const dy = event.clientY - (rect.top + rect.height / 2);
      const dist = Math.hypot(dx, dy) || 1;
      const reach = Math.min(3, dist / 90);
      const x = ((dx / dist) * reach).toFixed(2);
      const y = ((dy / dist) * reach).toFixed(2);
      pupils.forEach(p => { p.style.transform = `translate(${x}px, ${y}px)`; });
    }, { passive: true });
  }

  // ═════════════════════ keyboard shortcuts ════════════════════

  function initKeys() {
    const jumps = { 1: '#blockchain', 2: '#redis', 3: '#cli', 4: '#runtime' };

    addEventListener('keydown', event => {
      if (event.metaKey || event.ctrlKey || event.altKey) return;
      const tag = event.target.tagName;
      if (tag === 'INPUT' || tag === 'TEXTAREA' || event.target.isContentEditable) return;

      if (event.key === 't' || event.key === 'T') {
        $('#theme-toggle')?.click();
        return;
      }
      const target = jumps[event.key];
      if (target) {
        $(target)?.scrollIntoView({ behavior: still() ? 'auto' : 'smooth', block: 'start' });
      }
    });
  }

  // ════════════════════════════ boot ═══════════════════════════

  function start() {
    initScrollProgress();
    initHeadline();
    initBootLog();
    initHexField();
    initReveals();
    initSpotlight();
    initSliders();
    initMarquee();
    initArch();
    initFerris();
    initKeys();
  }

  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', start);
  } else {
    start();
  }
})();
