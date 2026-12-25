/* global document, window, location, requestAnimationFrame */

// Verbatim from the recorded session, cut to the fields and lines that matter.
// `at` is when a step is on screen (video seconds); `clock` is the session time
// it covers. In `out`, [r]…[/] is red, [g]…[/] green and [b]…[/] bright.
const STEPS = [
  {
    who: "You, to Claude Code",
    type: "The last shop/checkout-api build on Jenkins failed. Find out why, fix it, push, and get me a green build.",
    at: [2.9, 6.9],
    clock: [0, 0],
    typing: 2.4,
    caption: "Ask Claude Code to fix it.",
  },
  {
    who: "Claude runs ",
    type: "jenkins-cli history --job shop/checkout-api --limit 8 --json",
    at: [6.9, 11.7],
    clock: [0, 6.2],
    caption: "One call finds the failed stage and commit.",
    out: [
      '{ [b]"ok": true[/], "command": "history", "data": [{',
      '    "number": 4, [r]"result": "FAILURE"[/], …',
      '    "changes": [{ … "author": [b]"tom"[/], …',
      '      "message": [b]"Show the discount on each receipt line"[/] }], …',
      '    "failure": { [r]"stageName": "Unit tests"[/],',
      '      "stepName": "Shell Script",',
      '      "reason": "script returned exit code 1" }, … }, … ] }',
    ],
  },
  {
    who: "Claude runs ",
    type: "jenkins-cli logs --job shop/checkout-api --build 4 --failed --plain",
    at: [11.7, 16.1],
    clock: [6.2, 9.5],
    caption: "Reads only the failing stage's log.",
    out: [
      "+ java -cp build/classes TestRunner",
      "[r]FAIL  CartTest.discountIsRoundedOnce[/]",
      "[r]      expected 90.05 but was 90.06[/]",
      "      at CartTest.discountIsRoundedOnce(CartTest.java:27)",
      "PASS  CartTest.emptyCartIsZero",
      "PASS  CartTest.subtotalAddsQuantities",
      "PASS  CartTest.totalWithoutDiscount",
    ],
  },
  {
    who: "Claude edits ",
    type: "src/Cart.java",
    at: [16.1, 20.1],
    clock: [9.5, 28.5],
    wide: true,
    caption: "Claude fixes Cart.java and pushes.",
    out: [
      "  public BigDecimal total() { …",
      "[r]-   return lines.stream()[/]",
      "[r]-       .map(line -> line.unitPrice().multiply(BigDecimal.valueOf(line.quantity())))[/]",
      "[r]-       .map(amount -> amount.multiply(factor).setScale(2, RoundingMode.HALF_UP))[/]",
      "[r]-       .reduce(BigDecimal.ZERO.setScale(2), BigDecimal::add);[/]",
      "[g]+   return subtotal().multiply(factor).setScale(2, RoundingMode.HALF_UP);[/]",
      "  }",
    ],
  },
  {
    who: "Claude runs ",
    type: "jenkins-cli build shop/checkout-api --watch --json",
    at: [20.1, 26.4],
    clock: [28.5, 46],
    outAt: 4.4,
    caption: "Starts build 5 and waits for the result.",
    out: [
      '{ [b]"ok": true[/], "command": "build", "data": {',
      '    "job": "shop/checkout-api", …',
      '    "buildNumber": [b]5[/], "queued": false,',
      '    [g]"result": "SUCCESS"[/] } }',
    ],
  },
];

const STAGES = ["Checkout", "Build", "Unit tests", "Package", "Deploy staging"];
// Real stage durations of build #5, in milliseconds.
const STAGE_MS = [277, 4764, 2531, 1580, 2180];

// docs/performance.md, "Official Java CLI": default (WebSocket) mode.
const RACES = [
  { name: "Check the login", java: 597, ours: 14.7 },
  { name: "Read the last 200 lines of a 4.9 MB log", java: 618, ours: 59.9 },
  { name: "Read a job's configuration", java: 564, ours: 17.9 },
];

const HERO_END = 2.9;
const RERUN = STEPS[4].at[0] + 1.5;
const RERUN_LENGTH = 2.7;
const WIN = 26.4;
const BENCH = 29.8;
const END = 36.4;
const DURATION = 40;

const $ = (id) => document.getElementById(id);
const clamp = (x, lo = 0, hi = 1) => Math.min(hi, Math.max(lo, x));
const ease = (x) => 1 - (1 - clamp(x)) ** 4;
const inOut = (x) => {
  const c = clamp(x);
  return c < 0.5 ? 8 * c ** 4 : 1 - (-2 * c + 2) ** 4 / 2;
};
const mix = (a, b, k) => a + (b - a) * k;
/** 0 before `from`, 1 while shown, 0 after `to`. */
const shown = (t, from, to, fade = 0.3) =>
  Math.min(ease((t - from) / fade), 1 - clamp((t - to + fade) / fade));

function markup(line) {
  return line
    .replaceAll("&", "&amp;")
    .replaceAll("<", "&lt;")
    .replaceAll("[r]", '<b class="r">')
    .replaceAll("[g]", '<b class="g">')
    .replaceAll("[b]", "<b>")
    .replaceAll("[/]", "</b>");
}

function buildSteps() {
  for (const step of STEPS) {
    const el = document.createElement("div");
    el.className = step.out ? "step mono" : "step prompt";
    const lines = (step.out ?? []).map((line) => `<div>${markup(line)}</div>`);
    el.innerHTML = `<div class="cmd-line ${step.out ? "cmd" : ""}"><span class="who">${step.who}</span><span class="typed"></span><i class="caret"></i></div><div class="out ${step.wide ? "wide" : ""}">${lines.join("")}</div>`;
    $("steps").append(el);
    step.el = el;
  }
}

function buildRaces() {
  RACES.forEach((race, i) => {
    const el = document.createElement("div");
    el.className = "race";
    el.style.top = `${196 + i * 200}px`;
    el.innerHTML = `<h3>${race.name}</h3>
      <div class="lane"><span>jenkins-cli.jar</span><i></i><span></span></div>
      <div class="lane ours"><span>jenkins-cli</span><i></i><span></span></div>`;
    $("bench").append(el);
    race.el = el;
  });
}

/** Each stage of the build on screen: pending, running (with progress), ok, failed or skipped. */
function stageStates(t) {
  if (t >= RERUN - 0.3) {
    const total = STAGE_MS.reduce((a, b) => a + b, 0);
    let start = RERUN;
    return STAGE_MS.map((ms) => {
      const length = (ms / total) * RERUN_LENGTH;
      const k = (t - start) / length;
      start += length;
      if (k >= 1) return { state: "ok", since: t - start };
      return { state: k > 0 ? "running" : "pending", since: k * length };
    });
  }
  const times = [0.25, 0.55, 1.05];
  return STAGES.map((_, i) => {
    if (i > 2) return { state: "skipped", since: 0 };
    const since = t - times[i];
    if (since < 0) return { state: "pending", since };
    return { state: i === 2 ? "failed" : "ok", since };
  });
}

const FILL = { ok: "#30a46c", failed: "#e5484d" };

function drawPipe(t, x, y, scale) {
  const gap = 290;
  const left = 800 - 2 * gap;
  const states = stageStates(t);
  let svg = `<path d="M${left} 60H${left + 4 * gap}" stroke="#3a4150" stroke-width="12"/>`;
  states.forEach(({ state, since }, i) => {
    const cx = left + i * gap;
    const pop = 1 + 0.22 * Math.max(0, 1 - since / 0.35);
    if (state === "ok" || state === "failed") {
      const mark =
        state === "ok" ? "M-15 1L-4 12L16 -11" : "M-12 -12L12 12M12 -12L-12 12";
      svg += `<g transform="translate(${cx} 60) scale(${pop})"><circle r="38" fill="${FILL[state]}"/><path d="${mark}" fill="none" stroke="#0d0f13" stroke-width="8" stroke-linecap="round" stroke-linejoin="round"/></g>`;
    } else if (state === "running") {
      svg += `<g transform="translate(${cx} 60)"><circle r="32" fill="#0d0f13" stroke="#5a4316" stroke-width="12"/><circle r="32" fill="none" stroke="#f5a524" stroke-width="12" stroke-dasharray="70 132" transform="rotate(${t * 420})"/></g>`;
    } else {
      svg += `<circle cx="${cx}" cy="60" r="32" fill="#0d0f13" stroke="#3a4150" stroke-width="12"/>`;
    }
    const dim = state === "pending" || state === "skipped";
    svg += `<text x="${cx}" y="150" text-anchor="middle" font-size="36" font-weight="600" letter-spacing="-0.5" fill="${dim ? "#7d879b" : state === "failed" ? "#ff8a8d" : "#f2f4f8"}">${STAGES[i]}</text>`;
  });
  $("pipe").innerHTML = svg;
  $("pipe").style.transform = `translate(${x}px, ${y}px) scale(${scale})`;
}

function drawSteps(t) {
  for (const step of STEPS) {
    const [from, to] = step.at;
    const local = t - from;
    const visible = shown(t, from, to, 0.25);
    step.el.style.opacity = visible;
    if (visible === 0) continue;
    step.el.style.transform = `translateY(${mix(26, 0, ease(local / 0.4))}px)`;
    const typing = step.typing ?? 0.75;
    const typed = Math.round(clamp((local - 0.2) / typing) * step.type.length);
    step.el.querySelector(".typed").textContent = step.type.slice(0, typed);
    const waiting = step.outAt ?? typing + 0.45;
    step.el.querySelector(".caret").style.opacity = local < waiting ? 1 : 0;
    [...step.el.querySelectorAll(".out > div")].forEach((line, i) => {
      line.style.opacity = ease((local - waiting - i * 0.07) / 0.2);
    });
  }
}

function drawClock(t) {
  const step = STEPS.find(({ at }) => t >= at[0] && t < at[1]);
  $("clock").style.opacity = shown(t, STEPS[1].at[0], WIN, 0.25);
  const [from, to] = step?.clock ?? [0, 0];
  const k = step
    ? (t - step.at[0]) / (step.outAt ?? step.at[1] - step.at[0])
    : 0;
  const s = Math.floor(mix(from, to, clamp(k)));
  $("time").textContent = `0:${String(s).padStart(2, "0")}`;
  $("caption").textContent = step?.caption ?? "";
  $("caption").style.opacity = step
    ? shown(t, step.at[0], step.at[1], 0.25)
    : 0;
}

const seconds = (ms) =>
  ms >= 100 ? `${(ms / 1000).toFixed(2)} s` : `${ms.toFixed(1)} ms`;

function drawBench(t) {
  $("bench").style.opacity = shown(t, BENCH, END);
  let start = BENCH + 0.7;
  const longest = Math.max(...RACES.map(({ java }) => java));
  for (const race of RACES) {
    const elapsed = (t - start) * 1000;
    race.el.style.opacity = ease((elapsed + 350) / 300);
    const [java, ours] = race.el.querySelectorAll(".lane");
    for (const [lane, ms] of [
      [java, race.java],
      [ours, race.ours],
    ]) {
      lane.children[1].style.width = `${Math.max(elapsed > 0 ? 6 : 0, (clamp(elapsed, 0, ms) / longest) * 860)}px`;
      const times = Math.round(race.java / race.ours);
      lane.children[2].textContent =
        elapsed < ms
          ? ""
          : lane === ours
            ? `${seconds(ms)}, ${times}× faster`
            : seconds(ms);
    }
    start += race.java / 1000 + 0.45;
  }
}

function render(t) {
  const shrink = inOut((t - HERO_END + 0.5) / 0.7);
  const grow = inOut((t - WIN + 0.1) / 0.7);
  const k = shrink - grow;
  drawPipe(t, mix(0, 392, k), mix(454, 66, k), mix(1, 0.74, k));
  $("pipe").style.opacity = 1 - clamp((t - BENCH + 0.3) / 0.3);

  $("headline").style.top = "256px";
  $("headline").textContent =
    t < WIN ? "A Jenkins build failed." : "Green in 46 seconds.";
  $("headline").style.opacity =
    t < WIN
      ? 1 - ease((t - HERO_END + 0.5) / 0.25)
      : shown(t, WIN + 0.3, BENCH);

  const rerun = t >= RERUN - 0.3;
  const done = t >= RERUN + RERUN_LENGTH;
  $("job").style.opacity = shown(t, HERO_END + 0.1, WIN, 0.25);
  $("result").textContent = rerun
    ? done
      ? "#5 passed"
      : "#5 running"
    : "#4 failed";
  $("result").style.color = rerun ? (done ? "#4cc38a" : "#f5a524") : "#ff8a8d";

  drawSteps(t);
  drawClock(t);
  drawBench(t);
  $("end").style.opacity = ease((t - END) / 0.4);
}

buildSteps();
buildRaces();
render(0);
window.demo = { render, duration: DURATION };

// scripts/render-demo.ts opens the page with #frames and drives it itself.
if (location.hash !== "#frames") {
  const began = performance.now();
  const play = () => {
    render(((performance.now() - began) / 1000) % DURATION);
    requestAnimationFrame(play);
  };
  play();
}
