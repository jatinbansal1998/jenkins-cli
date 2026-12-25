/* global document, window, localStorage, navigator */

// Medians from docs/performance.md, "Compared with the official Jenkins CLI".
const OFFICIAL_DATA = [
  {
    task: "Print the version (startup)",
    wall: { jar: 94.62, rs: 2.08 },
    cpu: { jar: 138.15, rs: 1.94 },
    rss: { jar: 44.87, rs: 12.0 },
  },
  {
    task: "Check the login",
    wall: { jar: 596.58, rs: 14.66 },
    cpu: { jar: 376.78, rs: 5.7 },
    rss: { jar: 56.46, rs: 12.0 },
  },
  {
    task: "Read a job's configuration",
    wall: { jar: 564.21, rs: 17.89 },
    cpu: { jar: 355.85, rs: 9.1 },
    rss: { jar: 56.44, rs: 12.0 },
  },
  {
    task: "Last 200 lines of a 4.9 MB log",
    wall: { jar: 618.45, rs: 59.93 },
    cpu: { jar: 372.69, rs: 9.4 },
    rss: { jar: 56.62, rs: 12.12 },
  },
  {
    task: "The whole 4.9 MB log",
    wall: { jar: 656.44, rs: 84.74 },
    cpu: { jar: 515.76, rs: 24.7 },
    rss: { jar: 75.66, rs: 22.27 },
  },
  {
    task: "List jobs",
    wall: { jar: 630.77, rs: 98.47 },
    cpu: { jar: 395.47, rs: 41.52 },
    rss: { jar: 57.54, rs: 19.54 },
  },
];

function formatVal(value, metric) {
  if (metric === "rss") {
    return `${value.toFixed(1)} MiB`;
  }
  const formatted = value >= 10 ? value.toFixed(1) : value.toFixed(2);
  return `${formatted} ms`;
}

function formatRatio(ratio) {
  return `${ratio >= 10 ? Math.round(ratio) : ratio.toFixed(1)}×`;
}

function renderChart(container, rows, metric) {
  const maxVal = Math.max(
    ...rows.map((row) => Math.max(row[metric].jar, row[metric].rs)),
  );

  container.textContent = "";
  for (const row of rows) {
    const item = row[metric];
    const rowEl = document.createElement("div");
    rowEl.className = "bar-row";

    const label = document.createElement("div");
    label.className = "bar-label";
    label.textContent = row.task;

    const tracks = document.createElement("div");
    tracks.className = "bar-tracks";

    const series = [
      { cls: "jar", val: item.jar },
      { cls: "rs", val: item.rs },
    ];

    for (const s of series) {
      const track = document.createElement("div");
      track.className = "bar-track";

      const fill = document.createElement("div");
      fill.className = `bar-fill ${s.cls}`;
      const pct = Math.max(1.5, (s.val / maxVal) * 82);
      fill.style.width = `${pct.toFixed(2)}%`;

      const val = document.createElement("span");
      val.className = `bar-val ${s.cls}`;
      val.textContent = formatVal(s.val, metric);

      track.append(fill, val);
      tracks.append(track);
    }

    const badge = document.createElement("span");
    badge.className = "speedup-badge";
    badge.textContent = formatRatio(item.jar / item.rs);

    rowEl.append(label, tracks, badge);
    container.append(rowEl);
  }
}

function initChart() {
  const chart = document.getElementById("chart-official");
  if (!chart) {
    return;
  }
  renderChart(chart, OFFICIAL_DATA, "wall");
  const buttons = [...document.querySelectorAll("[data-metric]")];
  for (const btn of buttons) {
    btn.addEventListener("click", () => {
      for (const other of buttons) {
        other.setAttribute("aria-pressed", String(other === btn));
      }
      renderChart(chart, OFFICIAL_DATA, btn.getAttribute("data-metric"));
    });
  }
}

/** Plays the muted demo on load, unless the visitor asked for less motion. */
function initDemo() {
  const video = document.querySelector(".demo video");
  if (!video || window.matchMedia("(prefers-reduced-motion: reduce)").matches) {
    return;
  }
  // A browser that blocks autoplay leaves the poster and the controls.
  video.play().catch(() => undefined);
}

function initTabs() {
  for (const shell of document.querySelectorAll("[data-tabs]")) {
    const tabs = [...shell.querySelectorAll('[role="tab"]')];
    const panels = tabs
      .map((tab) => {
        const id = tab.getAttribute("data-panel");
        return id ? document.getElementById(id) : null;
      })
      .filter((p) => p !== null);

    function selectTab(target, focusTab) {
      for (let i = 0; i < tabs.length; i += 1) {
        const tab = tabs[i];
        const panel = panels[i];
        const active = tab === target;
        tab.setAttribute("aria-selected", String(active));
        tab.tabIndex = active ? 0 : -1;
        if (panel) {
          if (active) {
            panel.removeAttribute("hidden");
          } else {
            panel.setAttribute("hidden", "until-found");
          }
        }
      }
      if (focusTab) {
        target.focus();
      }
      target.scrollIntoView({
        block: "nearest",
        inline: "nearest",
      });
    }

    for (let i = 0; i < tabs.length; i += 1) {
      const tab = tabs[i];
      const panel = panels[i];
      tab.addEventListener("click", () => selectTab(tab, false));
      tab.addEventListener("keydown", (event) => {
        let nextIndex = -1;
        if (event.key === "ArrowRight") {
          nextIndex = (i + 1) % tabs.length;
        } else if (event.key === "ArrowLeft") {
          nextIndex = (i - 1 + tabs.length) % tabs.length;
        } else if (event.key === "Home") {
          nextIndex = 0;
        } else if (event.key === "End") {
          nextIndex = tabs.length - 1;
        }
        if (nextIndex >= 0) {
          event.preventDefault();
          selectTab(tabs[nextIndex], true);
        }
      });
      if (panel) {
        panel.addEventListener("beforematch", () => selectTab(tab, false));
      }
    }
  }
}

function currentStoredScheme() {
  try {
    const val = localStorage.getItem("color-scheme");
    return val === "light" || val === "dark" ? val : null;
  } catch {
    return null;
  }
}

function initThemeToggle() {
  const meta = document.querySelector('meta[name="color-scheme"]');
  const btn = document.getElementById("theme-toggle");
  if (!meta || !btn) {
    return;
  }

  const darkQuery = window.matchMedia("(prefers-color-scheme: dark)");

  function applyScheme(value) {
    meta.setAttribute(
      "content",
      value === "light" || value === "dark" ? value : "light dark",
    );
  }

  btn.addEventListener("click", () => {
    const system = darkQuery.matches ? "dark" : "light";
    const rendered = currentStoredScheme() ?? system;
    const target = rendered === "dark" ? "light" : "dark";
    try {
      if (target === system) {
        localStorage.removeItem("color-scheme");
        applyScheme(null);
      } else {
        localStorage.setItem("color-scheme", target);
        applyScheme(target);
      }
    } catch {
      applyScheme(target);
    }
  });

  window.addEventListener("storage", (event) => {
    if (event.key === "color-scheme") {
      applyScheme(event.newValue);
    }
  });
}

function initCopyButtons() {
  const status = document.getElementById("live-status");
  for (const btn of document.querySelectorAll("[data-copy-target]")) {
    btn.addEventListener("click", () => {
      const id = btn.getAttribute("data-copy-target");
      const target = id ? document.getElementById(id) : null;
      if (!target) {
        return;
      }
      const text = target.textContent?.trim() ?? "";
      if (!text || !navigator.clipboard) {
        return;
      }
      void navigator.clipboard.writeText(text).then(() => {
        const original = btn.textContent;
        btn.textContent = "Copied";
        btn.setAttribute("data-copied", "true");
        if (status) {
          status.textContent = "Command copied to clipboard.";
        }
        window.setTimeout(() => {
          btn.textContent = original;
          btn.removeAttribute("data-copied");
        }, 1600);
      });
    });
  }
}

initChart();
initDemo();
initTabs();
initThemeToggle();
initCopyButtons();
