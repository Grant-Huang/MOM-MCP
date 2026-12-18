// One navigation and status vocabulary for the local Web pages.
const momUI = (() => {
  const icons = {
    sidebar: '<rect x="3" y="4" width="18" height="16" rx="2"/><path d="M9 4v16"/>',
    dashboard: '<rect x="3" y="3" width="7" height="7" rx="1"/><rect x="14" y="3" width="7" height="7" rx="1"/><rect x="3" y="14" width="7" height="7" rx="1"/><rect x="14" y="14" width="7" height="7" rx="1"/>',
    settings: '<path d="M4 6h16M4 12h16M4 18h16"/><circle cx="8" cy="6" r="2" fill="white"/><circle cx="16" cy="12" r="2" fill="white"/><circle cx="10" cy="18" r="2" fill="white"/>',
    list: '<rect x="4" y="3" width="16" height="18" rx="2"/><path d="M8 8h8m-8 4h8m-8 4h6"/>',
    clock: '<circle cx="12" cy="12" r="9"/><path d="M12 7v5l3 2"/>',
    history: '<path d="M3 12a9 9 0 1 1 3 6.7M3 5v7h7m2-5v5l3 2"/>',
    plug: '<path d="M9 3v5m6-5v5M7 8h10v3a5 5 0 0 1-10 0zm5 8v5"/>',
    info: '<circle cx="12" cy="12" r="9"/><path d="M12 11v5m0-8h.01"/>',
    // Environment glyphs: R built-in simulation, S isolated test, P production,
    // U unverified source. Text and color always accompany the icon.
    flask: '<path d="M9.5 3h5M10.5 3v5.2L5.6 16.9A2.6 2.6 0 0 0 8 20.5h8a2.6 2.6 0 0 0 2.4-3.6L13.5 8.2V3"/><path d="M8 14h8"/>',
    shield: '<path d="M12 3.5 19 6v5.2c0 4.8-3.2 7.7-7 9.3-3.8-1.6-7-4.5-7-9.3V6z"/><path d="M9.5 11.5l2 2 3.5-3.5"/>',
    globe: '<circle cx="12" cy="12" r="9"/><path d="M3 12h18M12 3c3.2 3.6 3.2 14.4 0 18-3.2-3.6-3.2-14.4 0-18"/>',
    question: '<circle cx="12" cy="12" r="9"/><path d="M9.4 9.3a2.7 2.7 0 1 1 4 2.4c-.9.5-1.4 1-1.4 2m0 3.1h.01"/>',
  };
  const glyph = name =>
    `<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linecap="round" stroke-linejoin="round" focusable="false" aria-hidden="true">${icons[name] ?? icons.question}</svg>`;
  for (const element of document.querySelectorAll("[data-icon]")) {
    element.innerHTML = glyph(element.dataset.icon);
  }

  document.querySelector(".skip-link").addEventListener("click", event => {
    event.preventDefault();
    document.getElementById("main").focus();
  });
  const shell = document.getElementById("shell");
  const narrow = window.matchMedia("(max-width: 620px)");
  const toggle = document.getElementById("collapse");
  const storageKey = "mom-ui-sidebar-collapsed";
  let collapsed = false;
  try {
    collapsed = localStorage.getItem(storageKey) === "1";
  } catch {
    // The controls still work when the browser disallows persistent storage.
  }
  function updateSidebar() {
    const compact = collapsed || narrow.matches;
    shell.classList.toggle("collapsed", compact);
    toggle.setAttribute("aria-expanded", String(!compact));
    const label = compact ? "展开侧栏" : "折叠侧栏";
    toggle.setAttribute("aria-label", label);
    toggle.title = label;
  }
  toggle.addEventListener("click", () => {
    collapsed = !collapsed;
    try { localStorage.setItem(storageKey, collapsed ? "1" : "0"); } catch {}
    updateSidebar();
  });
  narrow.addEventListener("change", updateSidebar);
  updateSidebar();

  function navigation(current, mode, crumb) {
    for (const group of shell.querySelectorAll("[data-nav-mode]")) {
      group.hidden = group.dataset.navMode !== mode;
    }
    for (const link of shell.querySelectorAll("[data-nav]")) {
      if (link.dataset.nav === current) link.setAttribute("aria-current", "page");
      else link.removeAttribute("aria-current");
    }
    for (const link of shell.querySelectorAll("[data-view]")) {
      link.toggleAttribute("data-active", link.dataset.view === mode);
      if (link.dataset.view === mode) link.setAttribute("aria-current", "true");
      else link.removeAttribute("aria-current");
    }
    if (crumb) document.getElementById("crumb").textContent = crumb;
  }
  navigation(shell.dataset.current, shell.dataset.mode);

  function feedback(element, message, tone = "neutral") {
    element.classList.remove("neutral", "info", "success", "warning", "error");
    element.classList.add(tone);
    element.textContent = message;
  }
  // Keep detailed responses available for acceptance work. The operator can collapse
  // the disclosure and the next request will respect that choice.
  function result(output, message, tone, value) {
    const detail = output.closest("details");
    const summary = document.getElementById("feedback");
    if (value === undefined) summary.setAttribute("role", "status");
    else summary.removeAttribute("role");
    detail.hidden = value === undefined;
    output.textContent = value === undefined ? "" : JSON.stringify(value, null, 2);
    feedback(summary, message, tone);
  }
  return { navigation, feedback, result, icon: glyph };
})();
