// The canvas viewer: a board of artboards to pan and zoom around, each a
// screen in an iframe at its frame's size, with arrows for the flows the
// screens link. The app serves the board's layout at `?board` and tells the
// page what changed through window.__canvas.changed().
(() => {
  const $ = (id) => document.getElementById(id);
  const stage = $("stage"), world = $("world"), flows = $("flows");
  const boardUrl = location.href.split(/[?#]/)[0] + "?board";
  const saved = "canvas-view:" + location.pathname;
  const MIN_ZOOM = 0.05, MAX_ZOOM = 4, PAD = 64, LABEL = 28;
  const SVG = "http://www.w3.org/2000/svg";

  let view = null;            // { x, y, z }: the board's offset and scale
  let board = null;           // what the app last served
  const boards = new Map();   // id → { el, iframe, data, links }
  let selected = null, live = null;

  // ── Where the board is ───────────────────────────────────────────────────
  const apply = () => {
    world.style.transform = `translate(${view.x}px, ${view.y}px) scale(${view.z})`;
    const dot = 24 * Math.max(view.z, 0.25);
    stage.style.backgroundSize = `${dot}px ${dot}px`;
    stage.style.backgroundPosition = `${view.x}px ${view.y}px`;
    $("zoom").textContent = Math.round(view.z * 100) + "%";
    // Labels stay readable at any zoom, as wide as their screen looks.
    for (const { el, data } of boards.values()) {
      const label = el.querySelector(".label");
      label.style.transform = `scale(${1 / view.z})`;
      label.style.width = data.frame.width * view.z + "px";
    }
    sessionStorage.setItem(saved, JSON.stringify(view));
    // Rings and arrowheads keep their size on screen at any zoom.
    if (board) redraw();
    // So do pins, and the highlight and card stay on their element.
    if (board) { drawPins(); highlight(); placeCard(); }
  };
  const bounds = () => {
    let left = Infinity, top = Infinity, right = -Infinity, bottom = -Infinity;
    for (const { data } of boards.values()) {
      left = Math.min(left, data.x);
      top = Math.min(top, data.y - LABEL);
      right = Math.max(right, data.x + data.frame.width);
      bottom = Math.max(bottom, data.y + data.frame.height);
    }
    return left === Infinity ? null : { left, top, width: right - left, height: bottom - top };
  };
  const fit = () => {
    const b = bounds(), area = stage.getBoundingClientRect();
    if (!b) { view = { x: area.width / 2, y: area.height / 2, z: 1 }; return apply(); }
    const z = Math.min((area.width - PAD * 2) / b.width, (area.height - PAD * 2) / b.height, 1);
    view = { z: Math.max(z, MIN_ZOOM), x: 0, y: 0 };
    view.x = (area.width - b.width * view.z) / 2 - b.left * view.z;
    view.y = (area.height - b.height * view.z) / 2 - b.top * view.z;
    apply();
  };
  const zoomAt = (factor, cx, cy) => {
    const z = Math.min(MAX_ZOOM, Math.max(MIN_ZOOM, view.z * factor));
    view.x = cx - (cx - view.x) * (z / view.z);
    view.y = cy - (cy - view.y) * (z / view.z);
    view.z = z;
    apply();
  };
  const zoomCentre = (factor) => {
    const area = stage.getBoundingClientRect();
    zoomAt(factor, area.width / 2, area.height / 2);
  };

  // Trackpad: two fingers pan, a pinch (or ⌘ and the wheel) zooms at the pointer.
  stage.addEventListener("wheel", (e) => {
    e.preventDefault();
    const area = stage.getBoundingClientRect();
    if (e.ctrlKey || e.metaKey) {
      zoomAt(Math.exp(-e.deltaY * 0.01), e.clientX - area.left, e.clientY - area.top);
    } else {
      view.x -= e.deltaX;
      view.y -= e.deltaY;
      apply();
    }
  }, { passive: false });

  // Dragging the empty board moves it.
  let drag = null;
  stage.addEventListener("pointerdown", (e) => {
    if (e.button !== 0 && e.button !== 1) return;
    const onBoard = e.target.closest(".artboard");
    if (onBoard && e.button === 0) return;
    if (!onBoard) { select(null); leave(); }
    drag = { x: e.clientX, y: e.clientY, vx: view.x, vy: view.y };
    stage.setPointerCapture(e.pointerId);
    stage.classList.add("panning");
  });
  stage.addEventListener("pointermove", (e) => {
    if (!drag) return;
    view.x = drag.vx + e.clientX - drag.x;
    view.y = drag.vy + e.clientY - drag.y;
    apply();
  });
  const endDrag = () => { drag = null; stage.classList.remove("panning"); };
  stage.addEventListener("pointerup", endDrag);
  stage.addEventListener("pointercancel", endDrag);

  $("zoom-in").onclick = () => zoomCentre(1.25);
  $("zoom-out").onclick = () => zoomCentre(0.8);
  $("zoom").onclick = () => zoomCentre(1 / view.z);
  $("fit").onclick = fit;
  $("flows-toggle").onclick = () => {
    flows.classList.toggle("off");
    $("flows-toggle").classList.toggle("on", !flows.classList.contains("off"));
  };
  $("problems").onclick = () => {
    const list = $("problem-list");
    list.style.display = list.style.display === "block" ? "none" : "block";
  };

  // ── Picking and using artboards ──────────────────────────────────────────
  const select = (id) => {
    selected = id;
    for (const [key, { el }] of boards) el.classList.toggle("selected", key === id);
    showFrame();
  };

  // ── Platform and frames: changes go to the app, which saves canvas.json ──
  const send = (change) => {
    try { window.ipc.postMessage(JSON.stringify({ kind: "canvas_edit", change })); } catch (_) {}
  };
  const frameName = (id) => board?.frames?.find((f) => f.id === id)?.name || id;
  // The picker speaks for the selected screen if there is one, else for all.
  const showFrame = () => {
    if (!board) return;
    const one = selected && boards.get(selected)?.data;
    $("frame-label").innerHTML = "";
    const scope = document.createElement("span");
    scope.className = "scope";
    scope.textContent = one ? `${one.name} · ` : "";
    $("frame-label").append(scope, one ? one.frame.name : frameName(board.frame));
    for (const b of $("platform").querySelectorAll("button")) b.classList.toggle("on", b.dataset.platform === board.platform);
  };
  const closeMenu = () => { $("frame-menu").style.display = "none"; };
  const openMenu = () => {
    const menu = $("frame-menu"), one = selected && boards.get(selected)?.data;
    const current = one ? one.frame.id : board.frame;
    menu.replaceChildren();
    const heading = document.createElement("div");
    heading.className = "heading";
    heading.textContent = one ? `Frame for ${one.name}` : "Frame for all screens";
    menu.append(heading);
    const item = (label, size, on, pick) => {
      const button = document.createElement("button");
      button.innerHTML = `<span class="check">${on ? "✓" : ""}</span><span class="label"></span><span class="size"></span>`;
      button.querySelector(".label").textContent = label;
      button.querySelector(".size").textContent = size;
      button.onclick = () => { closeMenu(); pick(); };
      menu.append(button);
    };
    for (const f of board.frames) {
      item(f.name, `${f.width}×${f.height}`, f.id === current, () => send({ edit: "frame", frame: f.id, artboard: one ? one.id : null }));
    }
    if (one?.own_frame) {
      menu.append(Object.assign(document.createElement("div"), { className: "rule" }));
      item("Same as other screens", frameName(board.frame), false, () => send({ edit: "frame", frame: null, artboard: one.id }));
    }
    const at = $("frame-button").getBoundingClientRect();
    menu.style.left = at.left + "px";
    menu.style.display = "block";
  };
  $("frame-button").onclick = (e) => {
    e.stopPropagation();
    if ($("frame-menu").style.display === "block") closeMenu(); else openMenu();
  };
  for (const b of $("platform").querySelectorAll("button")) {
    b.onclick = () => { if (board && b.dataset.platform !== board.platform) send({ edit: "platform", platform: b.dataset.platform }); };
  }
  addEventListener("pointerdown", (e) => { if (!e.target.closest("#frame-menu, #frame-button")) closeMenu(); }, true);
  // Using a screen: its own clicks and scrolling, until Done or Escape.
  const enter = (id) => {
    leave();
    const entry = boards.get(id);
    if (!entry) return;
    live = id;
    entry.el.classList.add("live");
    $("hint-text").textContent = `Using ${entry.data.name}`;
    $("hint").style.display = "flex";
  };
  const leave = () => {
    if (!live) return;
    boards.get(live)?.el.classList.remove("live");
    live = null;
    $("hint").style.display = "none";
  };
  $("done").onclick = leave;
  addEventListener("keydown", (e) => {
    if (e.key === "Escape") {
      if (annotating && !playing()) { if (picked) closeCard(); else stopAnnotating(); return; }
      if (playing()) stop();
      leave();
      closeMenu();
      $("problem-list").style.display = "none";
    }
  });

  // ── Flows: arrows from the elements that link to where they go ──────────
  // Screens link as ordinary pages do: the artboard a URL is the page of.
  const bare = (url) => url.split(/[?#]/)[0];
  const boardAt = (url) => {
    const page = bare(url);
    for (const [id, { data }] of boards) if (data.exists && bare(data.url) === page) return id;
    return null;
  };
  const targetOf = (el, doc) => {
    try { return boardAt(new URL(el.getAttribute("href"), doc.baseURI).href); } catch (_) { return null; }
  };
  const readLinks = (id) => {
    const entry = boards.get(id);
    if (!entry) return;
    entry.links = [];
    let doc;
    try { doc = entry.iframe.contentDocument; } catch (_) { return; }
    if (!doc) return;
    const height = entry.data.frame.height, width = entry.data.frame.width;
    for (const el of doc.querySelectorAll("a[href], area[href]")) {
      const to = targetOf(el, doc);
      if (!to || to === id || !boards.has(to)) continue;
      const r = el.getBoundingClientRect();
      // Scrolled out of the screen: no arrow from it.
      if (r.bottom < 0 || r.top > height || r.right < 0 || r.left > width || (r.width === 0 && r.height === 0)) continue;
      entry.links.push({ to, rect: { x: r.left, y: r.top, width: r.width, height: r.height } });
    }
  };
  const svg = (tag, attrs) => {
    const el = document.createElementNS(SVG, tag);
    for (const [k, v] of Object.entries(attrs)) el.setAttribute(k, v);
    return el;
  };
  // Connections as a prototyping tool draws them: a ring on the element that
  // links, a smooth curve, and an open arrowhead at the middle of the target
  // screen's near edge — its left edge going forward, its right edge going back.
  const drawFlows = () => {
    // Where linking elements are right now: screens settle, scroll and change.
    for (const id of boards.keys()) readLinks(id);
    flows.replaceChildren();
    // One screen pixel, in board units: rings, heads and lines keep their size.
    const unit = 1 / Math.max(view.z, 0.05);
    for (const { data, links } of boards.values()) {
      for (const link of links || []) {
        const target = boards.get(link.to)?.data;
        if (!target) continue;
        const r = link.rect;
        const head = 6 * unit, gap = 5 * unit;
        // Stacked more than side by side: out of the element's bottom or top,
        // into the middle of the target's top or bottom edge.
        const across = Math.max(target.x - (data.x + data.frame.width), data.x - (target.x + target.frame.width));
        const down = Math.max(target.y - (data.y + data.frame.height), data.y - (target.y + target.frame.height));
        let sx, sy, d, chevron;
        if (down > across) {
          const dir = target.y > data.y ? 1 : -1;
          sx = data.x + r.x + r.width / 2;
          sy = data.y + r.y + (dir > 0 ? r.height : 0);
          // Down a little right of the middle, up a little left: a pair that links
          // both ways reads as two lines.
          const ex = target.x + target.frame.width / 2 + dir * 24;
          const ey = (dir > 0 ? target.y : target.y + target.frame.height) - dir * gap;
          const bend = Math.max(80, Math.abs(ey - sy) * 0.45);
          d = `M ${sx} ${sy} C ${sx} ${sy + dir * bend}, ${ex} ${ey - dir * bend}, ${ex} ${ey}`;
          chevron = `M ${ex - head * 0.75} ${ey - dir * head} L ${ex} ${ey} L ${ex + head * 0.75} ${ey - dir * head}`;
        } else {
          // Side by side: into the middle of its left edge going forward, its right edge going back.
          const dir = target.x >= data.x + data.frame.width / 2 ? 1 : -1;
          sx = data.x + r.x + (dir > 0 ? r.width : 0);
          sy = data.y + r.y + r.height / 2;
          const ex = (dir > 0 ? target.x : target.x + target.frame.width) - dir * gap;
          const ey = target.y + target.frame.height / 2;
          const bend = Math.max(80, Math.abs(ex - sx) * 0.45);
          d = `M ${sx} ${sy} C ${sx + dir * bend} ${sy}, ${ex - dir * bend} ${ey}, ${ex} ${ey}`;
          chevron = `M ${ex - dir * head} ${ey - head * 0.75} L ${ex} ${ey} L ${ex - dir * head} ${ey + head * 0.75}`;
        }
        flows.append(
          svg("rect", { class: "source", x: data.x + r.x - 2 * unit, y: data.y + r.y - 2 * unit, "stroke-width": 1.5 * unit,
            width: r.width + 4 * unit, height: r.height + 4 * unit, rx: Math.min(r.height / 2, 10) + 2 * unit }),
          svg("path", { d, "stroke-width": 2 * unit }),
          svg("path", { d: chevron, "stroke-width": 2 * unit }),
          svg("circle", { class: "ring", cx: sx, cy: sy, r: 5 * unit, "stroke-width": 2 * unit }),
        );
      }
    }
  };
  // At most once a frame, however many things ask.
  let drawing = false;
  const redraw = () => {
    if (drawing) return;
    drawing = true;
    requestAnimationFrame(() => { drawing = false; drawFlows(); });
  };

  // ── Artboards from the board the app serves ─────────────────────────────
  const make = (data) => {
    const el = document.createElement("div");
    el.className = "artboard";
    el.innerHTML = `<div class="label"><span class="name"></span><span class="start"></span></div><div class="screen"></div>`;
    const iframe = document.createElement("iframe");
    iframe.addEventListener("load", () => {
      redraw();
      probe(el.dataset.id, iframe);
      // Arrows follow the screen as it settles and changes: styles and fonts
      // arriving, content changing size or rewritten by its own scripts,
      // scrolling. Styles the app serves can land after `load`, so look again
      // a few times too.
      try {
        const win = iframe.contentWindow, doc = iframe.contentDocument;
        win.addEventListener("scroll", redraw, { passive: true });
        win.addEventListener("resize", redraw);
        doc.fonts?.ready.then(redraw);
        for (const sheet of doc.querySelectorAll("link[rel=stylesheet]")) sheet.addEventListener("load", redraw);
        new win.ResizeObserver(redraw).observe(doc.body || doc.documentElement);
        new win.MutationObserver(redraw).observe(doc.documentElement, { subtree: true, childList: true, attributes: true });
        for (const wait of [100, 300, 800, 2000]) setTimeout(redraw, wait);
      } catch (_) {}
    });
    el.querySelector(".screen").append(iframe);
    el.addEventListener("pointerdown", (e) => { if (live !== el.dataset.id) select(el.dataset.id); e.stopPropagation(); });
    el.addEventListener("dblclick", () => enter(el.dataset.id));
    world.append(el);
    return { el, iframe, data, links: [] };
  };
  const place = (entry, data) => {
    const { el, iframe } = entry;
    el.dataset.id = data.id;
    Object.assign(el.style, { left: data.x + "px", top: data.y + "px", width: data.frame.width + "px", height: data.frame.height + "px" });
    el.querySelector(".name").textContent = data.name;
    el.querySelector(".start").textContent = board.start === data.id ? "Start" : "";
    const screen = el.querySelector(".screen");
    screen.querySelector(".missing")?.remove();
    if (!data.exists) {
      const missing = document.createElement("div");
      missing.className = "missing";
      missing.textContent = `${data.file} doesn't exist yet.`;
      screen.append(missing);
    }
    // Again once its file appears, not only when it moves.
    const src = data.exists ? data.url : "about:blank";
    if (iframe.dataset.src !== src) {
      iframe.dataset.src = src;
      iframe.src = src;
    }
    entry.data = data;
  };
  const render = () => {
    document.title = board.name;
    $("title").textContent = board.name;
    const seen = new Set();
    for (const data of board.artboards) {
      seen.add(data.id);
      place(boards.get(data.id) || (boards.set(data.id, make(data)), boards.get(data.id)), data);
    }
    for (const [id, { el }] of boards) {
      if (!seen.has(id)) { el.remove(); boards.delete(id); }
    }
    if (live && !boards.has(live)) leave();
    if (selected && !boards.has(selected)) select(null);
    showFrame();
    $("empty").style.display = boards.size ? "none" : "flex";
    const problems = board.problems || [];
    $("problems").style.display = problems.length ? "inline-flex" : "none";
    $("problems").textContent = problems.length === 1 ? "1 problem" : `${problems.length} problems`;
    $("problem-list").replaceChildren(...problems.map((p) => Object.assign(document.createElement("div"), { textContent: p })));
    if (!problems.length) $("problem-list").style.display = "none";
    redraw();
  };
  const load = async () => {
    const before = board?.platform;
    const wasEmpty = !board?.artboards?.length;
    try {
      board = await (await fetch(boardUrl, { cache: "no-store" })).json();
    } catch (e) {
      board = { name: "Canvas", platform: "mobile", frames: [], artboards: [], problems: [`Couldn't read the canvas: ${e}`] };
    }
    render();
    // Another platform resizes every screen: show them all again. So do the
    // first screens on a board that had none (a new canvas, as the agent
    // fills it), rather than keeping the empty board's view of nothing.
    const firstScreens = wasEmpty && board.artboards?.length;
    if (!view || firstScreens || (before && before !== board.platform)) fit(); else apply();
  };

  // ── Annotating inside screens ───────────────────────────────────────────
  // Screens report what's under the pointer; the board draws the highlight,
  // the comment card and the pins at its own size, whatever the zoom.
  let annotating = false, hover = null, picked = null, nextNote = 1;
  const notes = [];               // { id, artboard, el, n }
  const probed = new WeakSet();   // documents listened to
  const annCard = $("ann-card"), annText = annCard.querySelector("textarea");
  // Where an element in a screen is in the board's own viewport.
  const onBoard = (id, el) => {
    const entry = boards.get(id);
    if (!entry || !el.isConnected) return null;
    const box = entry.el.querySelector(".screen").getBoundingClientRect(), r = el.getBoundingClientRect();
    return { x: box.left + r.left * view.z, y: box.top + r.top * view.z, width: r.width * view.z, height: r.height * view.z, r };
  };
  const tagOf = (el) => {
    let s = el.localName;
    if (el.id) s += "#" + el.id;
    const cls = [...el.classList].slice(0, 2);
    if (cls.length) s += "." + cls.join(".");
    return s;
  };
  const highlight = () => {
    const target = picked || hover;
    const at = target && onBoard(target.id, target.el);
    if (!annotating || !at) { $("ann-box").style.display = $("ann-tag").style.display = "none"; return; }
    Object.assign($("ann-box").style, { display: "block", left: at.x + "px", top: at.y + "px", width: at.width + "px", height: at.height + "px" });
    $("ann-tag").textContent = `${tagOf(target.el)}  ${Math.round(at.r.width)}×${Math.round(at.r.height)}`;
    Object.assign($("ann-tag").style, { display: "block", left: Math.max(0, at.x) + "px", top: (at.y > 64 ? at.y - 22 : at.y + at.height + 4) + "px" });
  };
  const placeCard = () => {
    const at = picked && onBoard(picked.id, picked.el);
    if (!at) return;
    const below = at.y + at.height + 150 < innerHeight;
    Object.assign(annCard.style, {
      left: Math.min(Math.max(8, at.x), innerWidth - 308) + "px",
      top: (below ? at.y + at.height + 8 : Math.max(44, at.y - 150)) + "px",
    });
  };
  const openCard = (id, el) => {
    picked = { id, el };
    hover = null;
    highlight();
    placeCard();
    annCard.style.display = "block";
    $("ann-banner").style.display = "none";
    annText.value = "";
    annText.focus();
  };
  const closeCard = () => {
    picked = null;
    annCard.style.display = "none";
    if (annotating) $("ann-banner").style.display = "block";
    highlight();
  };
  const drawPins = () => {
    const layer = $("pins");
    layer.replaceChildren();
    for (const note of notes) {
      const data = boards.get(note.artboard)?.data;
      if (!note.n || !data || !note.el.isConnected) continue;
      const r = note.el.getBoundingClientRect();
      const pin = Object.assign(document.createElement("div"), { className: "pin", textContent: note.n });
      Object.assign(pin.style, { left: data.x + r.left + "px", top: data.y + r.top + "px", transform: `scale(${1 / view.z})` });
      layer.append(pin);
    }
  };
  const submitNote = () => {
    const comment = annText.value.trim();
    if (!picked || !comment) { annText.focus(); return; }
    const { id, el } = picked, data = boards.get(id)?.data, at = onBoard(id, el);
    if (!data || !at) { closeCard(); return; }
    const info = window.__chat?.details ? window.__chat.details(el) : {};
    // What to picture: around the element, within what the board shows.
    const area = stage.getBoundingClientRect(), pad = 12 * view.z;
    const left = Math.max(area.left, at.x - pad), top = Math.max(area.top, at.y - pad);
    const right = Math.min(area.right, at.x + at.width + pad), bottom = Math.min(area.bottom, at.y + at.height + pad);
    const crop = right - left > 2 && bottom - top > 2
      ? { x: left, y: top, width: right - left, height: bottom - top }
      : { x: area.left, y: area.top, width: area.width, height: area.height };
    const note = { id: nextNote++, artboard: id, el };
    notes.push(note);
    picked = null;
    // Out of the way before the app takes its picture, arrows and pins too,
    // until the app says it has it (or it's clearly not coming).
    annCard.style.display = "none";
    $("ann-box").style.display = $("ann-tag").style.display = "none";
    document.body.classList.add("capturing");
    setTimeout(() => document.body.classList.remove("capturing"), 4000);
    const r = at.r;
    requestAnimationFrame(() => requestAnimationFrame(() => {
      try {
        window.ipc.postMessage(JSON.stringify({
          kind: "annotation", id: note.id, comment, ...info,
          rect: { x: r.left, y: r.top, width: r.width, height: r.height },
          viewport: { width: data.frame.width, height: data.frame.height },
          url: bare(data.url), title: data.name, crop, zoom: view.z,
          screen: { canvas: board.name, artboard: id, name: data.name, file: data.file },
        }));
      } catch (_) {}
      if (annotating) $("ann-banner").style.display = "block";
    }));
  };
  $("ann-add").onclick = submitNote;
  annText.addEventListener("keydown", (e) => {
    e.stopPropagation();
    if (e.key === "Enter" && !e.shiftKey) { e.preventDefault(); submitNote(); }
    if (e.key === "Escape") { e.preventDefault(); closeCard(); }
  });
  // A click on the board away from the open card only closes it.
  addEventListener("pointerdown", (e) => { if (picked && !e.target.closest("#ann-card")) closeCard(); }, true);
  // The bar's own button; the app is told, so it can pick it up again after a reload.
  $("annotate-button").onclick = () => {
    const on = !annotating;
    annotate(on);
    try { window.ipc.postMessage(JSON.stringify({ kind: on ? "annotate_on" : "annotate_off" })); } catch (_) {}
  };
  const stopAnnotating = () => {
    annotate(false);
    try { window.ipc.postMessage(JSON.stringify({ kind: "annotate_off" })); } catch (_) {}
  };
  // A screen's document, listened to while annotating: its own clicks stop here.
  const probe = (id, iframe) => {
    let doc, win;
    try { doc = iframe.contentDocument; win = iframe.contentWindow; } catch (_) { return; }
    if (!doc || probed.has(doc)) return;
    probed.add(doc);
    doc.documentElement.style.cursor = annotating ? "crosshair" : "";
    const swallow = (e) => {
      if (!annotating) return;
      e.preventDefault();
      e.stopImmediatePropagation();
    };
    for (const type of ["mousedown", "mouseup", "pointerdown", "pointerup", "dblclick", "contextmenu", "submit"]) {
      doc.addEventListener(type, swallow, true);
    }
    doc.addEventListener("click", (e) => {
      if (!annotating) return;
      swallow(e);
      if (picked) closeCard();
      else if (e.target instanceof win.Element) openCard(id, e.target);
    }, true);
    doc.addEventListener("mousemove", (e) => {
      if (!annotating || picked) return;
      hover = e.target instanceof win.Element ? { id, el: e.target } : null;
      highlight();
    }, true);
    doc.addEventListener("mouseout", (e) => {
      if (annotating && !picked && !e.relatedTarget) { hover = null; highlight(); }
    }, true);
    doc.addEventListener("keydown", (e) => {
      if (!annotating || e.key !== "Escape") return;
      e.preventDefault();
      if (picked) closeCard(); else stopAnnotating();
    }, true);
    win.addEventListener("scroll", () => { highlight(); placeCard(); drawPins(); }, { passive: true, capture: true });
  };
  const annotate = (on) => {
    annotating = on;
    $("annotate-button").classList.toggle("on", on);
    if (on) { leave(); closeMenu(); }
    stage.classList.toggle("annotating", on);
    for (const [id, { iframe }] of boards) {
      probe(id, iframe);
      try { iframe.contentDocument.documentElement.style.cursor = on ? "crosshair" : ""; } catch (_) {}
    }
    $("ann-banner").style.display = on && !picked ? "block" : "none";
    if (!on) { hover = null; picked = null; annCard.style.display = "none"; }
    highlight();
  };

  // ── Playing the prototype: one screen at a time, following its links ────
  const player = $("play-screen");
  let trail = [], stepping = false;
  const playing = () => $("play").style.display === "flex";
  // The frame at the screen's size, scaled down only to fit.
  const fitPlay = (frame) => {
    const area = $("play-stage").getBoundingClientRect();
    const scale = Math.min(1, (area.width - 48) / frame.width, (area.height - 48) / frame.height);
    Object.assign($("play-box").style, { width: frame.width * scale + "px", height: frame.height * scale + "px" });
    Object.assign($("play-frame").style, { width: frame.width + "px", height: frame.height + "px", transform: `scale(${scale})` });
  };
  const show = (id) => {
    const data = boards.get(id)?.data;
    if (!data) return;
    $("play-title").textContent = data.name;
    $("play-back").disabled = trail.length < 2;
    fitPlay(data.frame);
  };
  const goTo = (id) => {
    const data = boards.get(id)?.data;
    if (!data) return;
    stepping = true;
    player.src = data.url;
    show(id);
  };
  const play = () => {
    if (!board || !boards.size) return;
    leave();
    closeMenu();
    const start = (selected && boards.has(selected) && selected) || (board.start && boards.has(board.start) && board.start) || boards.keys().next().value;
    trail = [start];
    $("play").style.display = "flex";
    goTo(start);
  };
  const stop = () => {
    $("play").style.display = "none";
    player.src = "about:blank";
  };
  // Clicking what isn't a link shows where the links are.
  const hotspots = (doc) => {
    const links = [...doc.querySelectorAll("a[href], area[href]")].filter((el) => targetOf(el, doc));
    for (const el of links) {
      el.style.setProperty("outline", "2px solid rgb(37 99 235 / 0.55)", "important");
      el.style.setProperty("outline-offset", "2px", "important");
    }
    setTimeout(() => links.forEach((el) => { el.style.removeProperty("outline"); el.style.removeProperty("outline-offset"); }), 450);
  };
  player.addEventListener("load", () => {
    let url;
    try { url = player.contentWindow.location.href; } catch (_) { return; }
    if (url === "about:blank") return;
    const id = boardAt(url);
    // Followed a link, rather than Back or Restart: a step forward.
    if (id && !stepping && trail[trail.length - 1] !== id) trail.push(id);
    stepping = false;
    if (id) show(id);
    else $("play-title").textContent = player.contentDocument?.title || url;
    try {
      const doc = player.contentDocument;
      doc.addEventListener("click", (e) => { if (!e.target.closest("a[href], area[href], button, input, select, textarea, label")) hotspots(doc); });
    } catch (_) {}
  });
  $("play-button").onclick = play;
  $("play-close").onclick = stop;
  $("play-restart").onclick = () => { trail = trail.slice(0, 1); goTo(trail[0]); };
  $("play-back").onclick = () => {
    if (trail.length < 2) return;
    trail.pop();
    goTo(trail[trail.length - 1]);
  };
  addEventListener("resize", () => { if (playing()) show(trail[trail.length - 1]); });

  // ── What the app tells the page ──────────────────────────────────────────
  const reloadFrame = (entry) => {
    try { entry.iframe.contentWindow.location.reload(); } catch (_) { entry.iframe.src = entry.iframe.src; }
  };
  window.__canvas = {
    // Files the board is made of changed: the board, a screen, or something screens share.
    changed: (urls) => {
      const strip = (u) => u.split(/[?#]/)[0];
      let manifest = false, shared = false;
      const screens = new Set();
      for (const url of urls.map(strip)) {
        if (url.endsWith("/canvas.json")) { manifest = true; continue; }
        const hit = [...boards.values()].filter((b) => strip(b.data.url) === url);
        if (hit.length) hit.forEach((b) => screens.add(b)); else shared = true;
      }
      // A screen that didn't exist may now: read the board again.
      if (manifest || [...boards.values()].some((b) => !b.data.exists)) load();
      // Screens whose file has only just appeared load when the board is read
      // again: reloading their placeholder now would cancel that.
      for (const entry of shared ? boards.values() : screens) if (entry.data.exists) reloadFrame(entry);
      // The screen being played too, when it's what changed.
      if (playing()) {
        let here = "";
        try { here = strip(player.contentWindow.location.href); } catch (_) {}
        if (shared || urls.map(strip).includes(here)) {
          stepping = true;
          try { player.contentWindow.location.reload(); } catch (_) {}
        }
      }
    },
    theme: (css) => { $("theme").textContent = css; },
    annotate: (on) => annotate(on),
    // The app has the annotation: number its pin as the message does.
    pinned: (id, n) => {
      document.body.classList.remove("capturing");
      const note = notes.find((x) => x.id === id);
      if (note) note.n = n;
      drawPins();
    },
    dropped: (id) => {
      document.body.classList.remove("capturing");
      const at = notes.findIndex((x) => x.id === id);
      if (at >= 0) notes.splice(at, 1);
      drawPins();
    },
    clearPins: () => { notes.length = 0; drawPins(); },
  };

  try { view = JSON.parse(sessionStorage.getItem(saved) || "null"); } catch (_) {}
  load();
})();
