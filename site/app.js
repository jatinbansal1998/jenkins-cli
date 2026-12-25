/* global document, window, localStorage, navigator, IntersectionObserver */

// Medians from docs/performance.md, "Compared with the official Jenkins CLI".
// The jar's -http mode does not apply to printing its version.
const OFFICIAL_DATA = [
  {
    task: "Print the version",
    wall: { jar: 94.62, ours: 2.08 },
    cpu: { jar: 138.15, ours: 1.94 },
    rss: { jar: 44.87, ours: 12.0 },
  },
  {
    task: "Check the login",
    wall: { jar: 596.58, http: 178.7, ours: 14.66 },
    cpu: { jar: 376.78, http: 242.03, ours: 5.7 },
    rss: { jar: 56.46, http: 50.54, ours: 12.0 },
  },
  {
    task: "Read a job's configuration",
    wall: { jar: 564.21, http: 168.83, ours: 17.89 },
    cpu: { jar: 355.85, http: 236.9, ours: 9.1 },
    rss: { jar: 56.44, http: 50.5, ours: 12.0 },
  },
  {
    task: "Last 200 lines of a 4.9 MB log",
    wall: { jar: 618.45, http: 221.65, ours: 59.93 },
    cpu: { jar: 372.69, http: 248.03, ours: 9.4 },
    rss: { jar: 56.62, http: 50.6, ours: 12.12 },
  },
  {
    task: "The whole 4.9 MB log",
    wall: { jar: 656.44, http: 206.1, ours: 84.74 },
    cpu: { jar: 515.76, http: 294.69, ours: 24.7 },
    rss: { jar: 75.66, http: 61.29, ours: 22.27 },
  },
  {
    task: "List jobs",
    wall: { jar: 630.77, http: 209.44, ours: 98.47 },
    cpu: { jar: 395.47, http: 253.73, ours: 41.52 },
    rss: { jar: 57.54, http: 51.53, ours: 19.54 },
  },
];

const SERIES = ["jar", "http", "ours"];

function formatVal(value, metric) {
  const digits = value >= 100 ? 0 : value >= 10 ? 1 : 2;
  return `${value.toFixed(digits)} ${metric === "rss" ? "MiB" : "ms"}`;
}

function renderChart(container, metric) {
  const max = Math.max(...OFFICIAL_DATA.map((row) => row[metric].jar));
  container.textContent = "";
  for (const row of OFFICIAL_DATA) {
    const label = document.createElement("div");
    label.className = "bar-label";
    label.textContent = row.task;

    const tracks = document.createElement("div");
    tracks.className = "bar-tracks";
    for (const name of SERIES) {
      const value = row[metric][name];
      if (value === undefined) {
        continue;
      }
      const track = document.createElement("div");
      track.className = `bar-track ${name}`;
      const fill = document.createElement("div");
      fill.className = "bar-fill";
      fill.style.width = `${Math.max(0.5, (value / max) * 82).toFixed(2)}%`;
      const text = document.createElement("span");
      text.textContent = formatVal(value, metric);
      track.append(fill, text);
      tracks.append(track);
    }

    const rowEl = document.createElement("div");
    rowEl.className = "bar-row";
    rowEl.append(label, tracks);
    container.append(rowEl);
  }
}

function initChart() {
  const chart = document.getElementById("chart-official");
  if (!chart) {
    return;
  }
  renderChart(chart, "wall");
  const buttons = [...document.querySelectorAll("[data-metric]")];
  for (const btn of buttons) {
    btn.addEventListener("click", () => {
      for (const other of buttons) {
        other.setAttribute("aria-pressed", String(other === btn));
      }
      renderChart(chart, btn.getAttribute("data-metric"));
    });
  }
}

/** Plays the muted demo while it is on screen, unless the visitor asked for less motion. */
function initDemo() {
  const video = document.querySelector(".demo video");
  if (!video || window.matchMedia("(prefers-reduced-motion: reduce)").matches) {
    return;
  }
  let pausedByPage = true;
  new IntersectionObserver(
    ([entry]) => {
      if (entry.isIntersecting && pausedByPage) {
        pausedByPage = false;
        // A browser that blocks autoplay leaves the poster and the controls.
        video.play().catch(() => undefined);
      } else if (!entry.isIntersecting && !video.paused) {
        // A visitor's own pause stays a pause when they scroll back.
        pausedByPage = true;
        video.pause();
      }
    },
    { threshold: 0.35 },
  ).observe(video);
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
