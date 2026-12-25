/* global document, window, location, requestAnimationFrame */

// The script is in shots, in video seconds. Commands and output are verbatim
// from four recorded Claude Code sessions, cut to the fields and lines that
// matter; … marks a cut. `clock` is the session time a shot covers.
// In text, [r]…[/] is red, [g]…[/] green and [b]…[/] bright.
const HOOK = { at: [0, 3.5] };
const COMMANDS = { at: [31.8, 34.9] };
const END = { at: [34.9, 38.8] };
const DURATION = 38.8;

const FIX = {
  job: "shop/checkout-api",
  stages: ["Checkout", "Build", "Unit tests", "Package", "Deploy staging"],
};
const FAILED = ["ok", "ok", "failed", "pending", "pending"];

const SHOTS = [
  {
    at: [3.5, 8.8],
    job: "shop/checkout-api",
    status: [[0, "Jenkinsfile, not pushed", "muted"]],
    stages: ["Build", "Unit tests", "Package", "Smoke test", "Deploy staging"],
    states: [
      [0, ["pending", "pending", "pending", "pending", "pending"]],
      [2.4, ["pending", "pending", "pending", "failed", "pending"]],
    ],
    caption: "Check a Jenkinsfile before pushing.",
    clock: [1, 8],
    blocks: [
      { at: 0.2, ask: "Check my Jenkinsfile before I push." },
      { at: 1.5, run: "jenkins-cli lint Jenkinsfile --json" },
      {
        at: 2.3,
        out: [
          '{ "ok": true, "command": "lint", "data": { … [r]"valid": false[/],',
          '    "errors": [{ [r]"message": "Unknown stage section \\"step\\". …"[/],',
          '      [b]"line": 23[/], "column": 5 }, … ] } }',
        ],
      },
    ],
  },
  {
    ...FIX,
    at: [8.8, 11.6],
    status: [[0, "#4 failed", "red"]],
    states: [[0, FAILED]],
    caption: "Ask Claude Code to fix a failed build.",
    blocks: [
      {
        at: 0.1,
        ask: "The last shop/checkout-api build on Jenkins failed. Find out why, fix it, push, and get me a green build.",
      },
    ],
  },
  {
    ...FIX,
    at: [11.6, 14.6],
    status: [[0, "#4 failed", "red"]],
    states: [[0, FAILED]],
    caption: "Finds the failing stage and commit.",
    clock: [0, 6],
    blocks: [
      {
        at: 0,
        run: "jenkins-cli history --job shop/checkout-api --limit 8 --json",
      },
      {
        at: 0.6,
        out: [
          '{ … "number": 4, … [r]"result": "FAILURE"[/], …',
          '    "changes": [{ … "author": [b]"tom"[/], …',
          '      "message": [b]"Show the discount on each receipt line"[/] }], …',
          '    "failure": { [r]"stageName": "Unit tests"[/], … }, … }',
        ],
      },
    ],
  },
  {
    ...FIX,
    at: [14.6, 17.6],
    status: [[0, "#4 failed", "red"]],
    states: [[0, FAILED]],
    caption: "Reads only the failing stage's log.",
    clock: [6, 9],
    blocks: [
      {
        at: 0,
        run: "jenkins-cli logs --job shop/checkout-api --build 4 --failed --plain",
      },
      {
        at: 0.6,
        out: [
          "[r]FAIL  CartTest.discountIsRoundedOnce[/]",
          "[r]      expected 90.05 but was 90.06[/]",
          "      at CartTest.discountIsRoundedOnce(CartTest.java:27)",
          "PASS  CartTest.emptyCartIsZero",
        ],
      },
    ],
  },
  {
    ...FIX,
    at: [17.6, 21.6],
    status: [
      [0, "#4 failed", "red"],
      [1.4, "#5 running", "amber"],
      [3.2, "#5 passed", "green"],
    ],
    // Stage times are build #5's own, scaled to fit.
    states: [
      [0, FAILED],
      [1.4, ["running", "pending", "pending", "pending", "pending"]],
      [1.5, ["ok", "running", "pending", "pending", "pending"]],
      [2.2, ["ok", "ok", "running", "pending", "pending"]],
      [2.6, ["ok", "ok", "ok", "running", "pending"]],
      [2.85, ["ok", "ok", "ok", "ok", "running"]],
      [3.2, ["ok", "ok", "ok", "ok", "ok"]],
    ],
    caption: "Fixes Cart.java and watches build 5 pass.",
    clock: [22, 46, 3.2],
    blocks: [
      { at: 0, who: "Claude edits", run: "src/Cart.java" },
      {
        at: 0.35,
        wide: true,
        out: [
          "[r]-  .map(amount -> amount.multiply(factor).setScale(2, RoundingMode.HALF_UP))[/]",
          "[r]-  .reduce(BigDecimal.ZERO.setScale(2), BigDecimal::add);[/]",
          "[g]+  return subtotal().multiply(factor).setScale(2, RoundingMode.HALF_UP);[/]",
        ],
      },
      { at: 1.3, run: "jenkins-cli build shop/checkout-api --watch --json" },
      {
        at: 3.2,
        out: ['{ … "buildNumber": 5, … [g]"result": "SUCCESS"[/] } }'],
      },
    ],
  },
  {
    at: [21.6, 26.6],
    job: "Jenkins",
    status: [
      [0, "", "muted"],
      [2.2, "1 running, 2 waiting", "amber"],
    ],
    // Three separate jobs, so no line joins them.
    loose: true,
    stages: ["checkout-load-test", "deploy-staging", "nightly-backup"],
    states: [
      [0, ["pending", "pending", "pending"]],
      [2.2, ["running", "pending", "pending"]],
    ],
    caption: "Check running builds and the queue.",
    clock: [1, 7],
    blocks: [
      { at: 0.2, ask: "What is running, and what is stuck in the queue?" },
      {
        at: 1.4,
        run: "jenkins-cli run --json; … jenkins-cli queue --json; …",
      },
      {
        at: 2.2,
        out: [
          '{ … [b]"fullJobName": "platform/checkout-load-test"[/], "number": 2, … }',
          '{ … "jobName": "part of platform » deploy-staging #2", …',
          '    "reason": [b]"Waiting for next available executor"[/], … }',
        ],
      },
    ],
  },
  {
    at: [26.6, 31.8],
    job: "shop/checkout-release",
    status: [
      [0, "#1 waiting for approval", "amber"],
      [2.5, "#1 deploying", "amber"],
      [3.7, "#1 passed", "green"],
    ],
    stages: ["Checkout", "Build", "Unit tests", "Package", "Deploy production"],
    states: [
      [0, ["ok", "ok", "ok", "ok", "waiting"]],
      [2.5, ["ok", "ok", "ok", "ok", "running"]],
      [3.7, ["ok", "ok", "ok", "ok", "ok"]],
    ],
    caption: "Approve a waiting Pipeline step.",
    clock: [1, 25, 3.7],
    blocks: [
      { at: 0.2, ask: "Approve the waiting shop/checkout-release step." },
      {
        at: 1.5,
        run: "jenkins-cli input approve --job shop/checkout-release … --yes --json",
      },
      {
        at: 2.4,
        out: [
          '{ "ok": true, … [g]"disposition": "approved"[/], …',
          '    "message": [b]"Deploy checkout-api to production?"[/] } } }',
        ],
      },
    ],
  },
];

const HERO_STAGES = ["Checkout", "Build", "Unit tests", "Package", "Deploy"];
const HERO_LIVE = ["ok", "ok", "ok", "running", "pending"];
const ALL_OK = ["ok", "ok", "ok", "ok", "ok"];

const COLORS = {
  red: "#ff8a8d",
  amber: "#f5a524",
  green: "#4cc38a",
  muted: "#a0aabb",
};
const FILL = { ok: "#30a46c", failed: "#e5484d" };
const MARK = {
  ok: "M-15 1L-4 12L16 -11",
  failed: "M-12 -12L12 12M12 -12L-12 12",
};

const $ = (id) => document.getElementById(id);
const clamp = (x, lo = 0, hi = 1) => Math.min(hi, Math.max(lo, x));
const ease = (x) => 1 - (1 - clamp(x)) ** 4;
const inOut = (x) => {
  const c = clamp(x);
  return c < 0.5 ? 8 * c ** 4 : 1 - (-2 * c + 2) ** 4 / 2;
};
const mix = (a, b, k) => a + (b - a) * k;
/** 0 before `from`, 1 while shown, 0 after `to`. */
const shown = (t, [from, to], fade = 0.25) =>
  Math.min(ease((t - from) / fade), 1 - clamp((t - to + fade) / fade));
/** The last [time, …] entry that has started. */
const current = (entries, local) =>
  entries.findLast(([at]) => local >= at) ?? entries[0];

function markup(text) {
  return text
    .replaceAll("&", "&amp;")
    .replaceAll("<", "&lt;")
    .replaceAll("[r]", '<b class="r">')
    .replaceAll("[g]", '<b class="g">')
    .replaceAll("[b]", "<b>")
    .replaceAll("[/]", "</b>");
}

function blockHtml({ ask, run, who = "Claude runs", out, wide }) {
  if (ask) {
    return `<div class="ask"><span class="who">You</span>${markup(ask)}</div>`;
  }
  if (run) {
    return `<div class="cmd mono"><span class="who">${who} </span>${markup(run)}</div>`;
  }
  const lines = out.map((line) => `<div>${markup(line)}</div>`).join("");
  return `<div class="out mono ${wide ? "wide" : ""}">${lines}</div>`;
}

for (const shot of SHOTS) {
  const el = document.createElement("div");
  el.className = "shot";
  el.innerHTML = shot.blocks.map(blockHtml).join("");
  $("shots").append(el);
  shot.el = el;
}

/** When each stop took its present state, so it can pop once. */
function stopsAt(entries, local) {
  const [at, states] = current(entries, local);
  return states.map((state, i) => {
    let since = at;
    for (const [earlier, list] of entries.toReversed()) {
      if (earlier > at) continue;
      if (list[i] !== state) break;
      since = earlier;
    }
    return { state, age: local - since };
  });
}

const ring = (stroke) =>
  `<circle r="32" fill="#0d0f13" stroke="${stroke}" stroke-width="12"/>`;

function stopSvg({ state, age }, t) {
  const pop = 1 + 0.22 * Math.max(0, 1 - age / 0.35);
  if (FILL[state]) {
    return `<g transform="scale(${pop})"><circle r="38" fill="${FILL[state]}"/><path d="${MARK[state]}" fill="none" stroke="#0d0f13" stroke-width="8" stroke-linecap="round" stroke-linejoin="round"/></g>`;
  }
  if (state === "running") {
    return `${ring("#5a4316")}<circle r="32" fill="none" stroke="#f5a524" stroke-width="12" stroke-dasharray="70 132" transform="rotate(${t * 420})"/>`;
  }
  if (state === "waiting") {
    const glow = 0.5 + 0.5 * Math.cos(t * 5);
    return `${ring("#f5a524")}<circle r="${mix(8, 14, glow)}" fill="#f5a524"/>`;
  }
  return ring("#3a4150");
}

function drawPipe({ stops, labels, labelAlpha = 1, alpha, loose, t, x, y, k }) {
  const count = labels.length;
  const gap = loose ? 460 : 290;
  const left = 800 - ((count - 1) * gap) / 2;
  let svg = loose
    ? ""
    : `<path d="M${left} 60H${left + (count - 1) * gap}" stroke="#3a4150" stroke-width="12"/>`;
  stops.forEach((stop, i) => {
    const cx = left + i * gap;
    const color =
      stop.state === "pending"
        ? "#8a94a8"
        : stop.state === "failed"
          ? COLORS.red
          : "#f2f4f8";
    svg += `<g transform="translate(${cx} 60)">${stopSvg(stop, t)}</g>
      <text x="${cx}" y="150" text-anchor="middle" font-size="36" font-weight="600" letter-spacing="-0.5" opacity="${labelAlpha}" fill="${color}">${labels[i]}</text>`;
  });
  $("pipe").innerHTML = svg;
  $("pipe").style.opacity = alpha;
  $("pipe").style.transform = `translate(${x}px, ${y}px) scale(${k})`;
}

const HERO = { x: 0, y: 440, k: 1 };
const STRIP = { x: 366, y: 66, k: 0.74 };

function drawHero(t) {
  const start = shown(t, [-1, HOOK.at[1] - 0.5], 0.3);
  const end = ease((t - END.at[0]) / 0.4);
  const visible = Math.max(start, end);
  $("hero").style.opacity = visible;
  // The install line leaves before the loop, so the last frame is the first.
  $("install").style.opacity = shown(t, [END.at[0] + 0.2, DURATION - 0.1], 0.4);

  if (t < HOOK.at[1]) {
    const k = inOut((t - HOOK.at[1] + 0.7) / 0.7);
    const moved = k > 0.5;
    drawPipe({
      stops: (moved ? SHOTS[0].states[0][1] : HERO_LIVE).map((state) => ({
        state,
        age: 9,
      })),
      labels: moved ? SHOTS[0].stages : HERO_STAGES,
      labelAlpha: Math.abs(1 - 2 * k),
      alpha: 1,
      t,
      x: mix(HERO.x, STRIP.x, k),
      y: mix(HERO.y, STRIP.y, k),
      k: mix(HERO.k, STRIP.k, k),
    });
  } else if (t >= END.at[0]) {
    const local = t - END.at[0];
    const live = [
      [0, ALL_OK],
      [DURATION - END.at[0] - 0.35, HERO_LIVE],
    ];
    drawPipe({
      stops: stopsAt(live, local),
      labels: HERO_STAGES,
      alpha: end,
      t,
      ...HERO,
    });
  }
}

function drawShots(t) {
  const shot = SHOTS.find(({ at }) => t >= at[0] && t < at[1]);
  for (const { el } of SHOTS) el.style.opacity = 0;
  $("job").style.opacity = 0;
  $("clock").style.opacity = 0;
  $("caption").style.opacity = 0;
  if (!shot) return;

  const index = SHOTS.indexOf(shot);
  const local = t - shot.at[0];
  const alpha = shown(t, shot.at);
  shot.el.style.opacity = alpha;
  shot.blocks.forEach((block, i) => {
    const el = shot.el.children[i];
    const k = ease((local - block.at) / 0.35);
    el.style.opacity = k;
    el.style.transform = `translateY(${mix(18, 0, k)}px)`;
  });

  // The strip only fades where the next shot shows a different pipeline.
  const same = (other) => other?.stages.join() === shot.stages.join();
  const from = same(SHOTS[index - 1]) || index === 0 ? -1 : shot.at[0];
  const to = same(SHOTS[index + 1]) ? DURATION : shot.at[1];
  const stripAlpha = shown(t, [from, to]);
  drawPipe({
    stops: stopsAt(shot.states, local),
    labels: shot.stages,
    loose: shot.loose,
    alpha: stripAlpha,
    t,
    ...STRIP,
  });
  $("job").style.opacity = index === 0 ? alpha : stripAlpha;
  $("job").children[0].textContent = shot.job;
  const [, status, color] = current(shot.status, local);
  $("status").textContent = status;
  $("status").style.color = COLORS[color];

  $("caption").textContent = shot.caption;
  $("caption").style.opacity = alpha;
  if (shot.clock) {
    const [a, b, by = shot.at[1] - shot.at[0] - 1.2] = shot.clock;
    const s = Math.floor(mix(a, b, clamp(local / by)));
    $("time").textContent = `0:${String(s).padStart(2, "0")}`;
    $("clock").style.opacity = alpha;
  }
}

function drawCommands(t) {
  const alpha = shown(t, COMMANDS.at);
  $("commands").style.opacity = alpha;
  if (alpha === 0) return;
  $("pipe").style.opacity = 0;
  [...$("commands").querySelectorAll("li")].forEach((el, i) => {
    const k = ease((t - COMMANDS.at[0] - 0.15 - i * 0.05) / 0.3);
    el.style.opacity = k;
    el.style.transform = `translateY(${mix(14, 0, k)}px)`;
  });
}

function render(t) {
  drawShots(t);
  drawHero(t);
  drawCommands(t);
}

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
