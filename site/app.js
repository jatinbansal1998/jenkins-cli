/* global document, window, localStorage, navigator */

const WARM_DATA = [
  {
    cmd: "--version",
    wall: { ts: 19.0, rs: 0.84, ratio: "23×" },
    cpu: { ts: 23.3, rs: 0.64, ratio: "37×" },
    rss: { ts: 44.7, rs: 5.5, ratio: "8.1×" },
  },
  {
    cmd: "--help",
    wall: { ts: 66.5, rs: 1.69, ratio: "39×" },
    cpu: { ts: 123.5, rs: 1.98, ratio: "63×" },
    rss: { ts: 85.4, rs: 6.1, ratio: "14×" },
  },
  {
    cmd: "list --json",
    wall: { ts: 35.9, rs: 4.85, ratio: "7.4×" },
    cpu: { ts: 59.7, rs: 4.7, ratio: "13×" },
    rss: { ts: 74.0, rs: 9.8, ratio: "7.6×" },
  },
  {
    cmd: "status --json",
    wall: { ts: 56.6, rs: 10.8, ratio: "5.3×" },
    cpu: { ts: 108.5, rs: 4.78, ratio: "23×" },
    rss: { ts: 87.1, rs: 8.0, ratio: "11×" },
  },
  {
    cmd: "history --json",
    wall: { ts: 55.5, rs: 11.9, ratio: "4.7×" },
    cpu: { ts: 105.0, rs: 6.33, ratio: "17×" },
    rss: { ts: 86.0, rs: 8.1, ratio: "11×" },
  },
  {
    cmd: "logs --tail 200",
    wall: { ts: 82.1, rs: 26.4, ratio: "3.1×" },
    cpu: { ts: 118.7, rs: 6.14, ratio: "19×" },
    rss: { ts: 89.3, rs: 8.1, ratio: "11×" },
  },
  {
    cmd: "auth status",
    wall: { ts: 29.6, rs: 4.22, ratio: "7.0×" },
    cpu: { ts: 53.6, rs: 2.29, ratio: "24×" },
    rss: { ts: 65.6, rs: 7.7, ratio: "8.5×" },
  },
];

const COLD_DATA = [
  {
    cmd: "list --json",
    wall: { ts: 60.0, rc: 35.3, rs: 50.0, ratio: "1.2×" },
    cpu: { ts: 74.1, rc: 16.8, rs: 18.8, ratio: "3.9×" },
    rss: { ts: 74.5, rc: 16.1, rs: 18.4, ratio: "4.0×" },
  },
  {
    cmd: "status --json",
    wall: { ts: 72.6, rc: 36.2, rs: 51.6, ratio: "1.4×" },
    cpu: { ts: 110.2, rc: 14.9, rs: 17.5, ratio: "6.3×" },
    rss: { ts: 80.9, rc: 16.2, rs: 18.3, ratio: "4.4×" },
  },
  {
    cmd: "history --json",
    wall: { ts: 72.7, rc: 36.4, rs: 52.9, ratio: "1.4×" },
    cpu: { ts: 98.3, rc: 16.2, rs: 18.3, ratio: "5.4×" },
    rss: { ts: 80.1, rc: 16.2, rs: 18.4, ratio: "4.4×" },
  },
  {
    cmd: "logs --tail 200",
    wall: { ts: 93.0, rc: 51.9, rs: 62.5, ratio: "1.5×" },
    cpu: { ts: 116.4, rc: 15.7, rs: 17.1, ratio: "6.8×" },
    rss: { ts: 83.5, rc: 16.3, rs: 18.4, ratio: "4.5×" },
  },
];

function formatVal(value, metric) {
  if (metric === "rss") {
    return `${value.toFixed(1)} MiB`;
  }
  const formatted = value >= 10 ? value.toFixed(1) : value.toFixed(2);
  return `${formatted} ms`;
}

function renderChart(container, rows, metric, includeRc) {
  const maxVal = Math.max(
    ...rows.map((row) =>
      Math.max(row[metric].ts, includeRc ? row[metric].rc : 0, row[metric].rs),
    ),
  );

  container.textContent = "";
  for (const row of rows) {
    const item = row[metric];
    const rowEl = document.createElement("div");
    rowEl.className = "bar-row";

    const label = document.createElement("div");
    label.className = "bar-label";
    label.textContent = row.cmd;

    const tracks = document.createElement("div");
    tracks.className = "bar-tracks";

    const series = includeRc
      ? [
          { cls: "ts", val: item.ts },
          { cls: "rc", val: item.rc },
          { cls: "rs", val: item.rs },
        ]
      : [
          { cls: "ts", val: item.ts },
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
    badge.textContent = item.ratio;

    rowEl.append(label, tracks, badge);
    container.append(rowEl);
  }
}

function initCharts() {
  const warmContainer = document.getElementById("chart-warm");
  const coldContainer = document.getElementById("chart-cold");
  if (warmContainer) {
    renderChart(warmContainer, WARM_DATA, "wall", false);
  }
  if (coldContainer) {
    renderChart(coldContainer, COLD_DATA, "wall", true);
  }

  for (const group of document.querySelectorAll("[data-metric-group]")) {
    const which = group.getAttribute("data-metric-group");
    const buttons = [...group.querySelectorAll("[data-metric]")];
    for (const btn of buttons) {
      btn.addEventListener("click", () => {
        const metric = btn.getAttribute("data-metric");
        if (!metric) {
          return;
        }
        for (const other of buttons) {
          other.setAttribute("aria-pressed", String(other === btn));
        }
        if (which === "warm" && warmContainer) {
          renderChart(warmContainer, WARM_DATA, metric, false);
        } else if (which === "cold" && coldContainer) {
          renderChart(coldContainer, COLD_DATA, metric, true);
        }
      });
    }
  }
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

initCharts();
initTabs();
initThemeToggle();
initCopyButtons();
