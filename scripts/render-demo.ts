/**
 * Renders the demo video from docs/media/demo/. Needs ffmpeg with libx264 and
 * libwebp, and `bunx playwright-core install chromium-headless-shell`.
 *
 *   bun scripts/render-demo.ts            # the shipped files
 *   bun scripts/render-demo.ts 3 12.5     # stills at these seconds, to check
 */
import { mkdir, rm } from "node:fs/promises";
import { join } from "node:path";
import { chromium, type Browser, type Page } from "playwright-core";

const FPS = 30;
const WORKERS = 4;
const POSTER_FRAME = 0;
const SAMPLE_AT = 16;
const root = join(import.meta.dir, "..");
const demo = join(root, "docs/media/demo");
const frames = join(root, "dist/demo-frames");

const framePath = (frame: number) =>
  join(frames, `${String(frame).padStart(5, "0")}.png`);

async function openDemo(browser: Browser): Promise<Page> {
  const page = await browser.newPage({
    viewport: { width: 1600, height: 900 },
  });
  await page.goto(`file://${join(demo, "index.html")}#frames`);
  // fonts.ready alone can resolve before a weight has been requested.
  await page.evaluate(
    "Promise.all([...document.fonts].map((font) => font.load())).then(() => undefined)",
  );
  return page;
}

async function capture(page: Page, seconds: number, path: string) {
  await page.evaluate(`window.demo.render(${seconds})`);
  await page.screenshot({ path });
}

async function ffmpeg(input: string[], options: string, output: string) {
  const child = Bun.spawn(
    ["ffmpeg", "-v", "error", "-y", ...input, ...options.split(" "), output],
    { stdout: "inherit", stderr: "inherit" },
  );
  if ((await child.exited) !== 0) {
    throw new Error(`ffmpeg could not write ${output}`);
  }
}

await rm(frames, { recursive: true, force: true });
await mkdir(frames, { recursive: true });
const browser = await chromium.launch();
try {
  const stills = process.argv.slice(2).map(Number);
  if (stills.length > 0) {
    const page = await openDemo(browser);
    for (const t of stills) await capture(page, t, join(frames, `at-${t}.png`));
  } else {
    const pages = await Promise.all(
      Array.from({ length: WORKERS }, () => openDemo(browser)),
    );
    // Pages take turns drawing frames, so any difference between them flickers.
    const samples = await Promise.all(
      pages.map(async (page) => {
        await page.evaluate(`window.demo.render(${SAMPLE_AT})`);
        return Bun.hash(await page.screenshot());
      }),
    );
    if (new Set(samples).size > 1) {
      throw new Error("The browser pages draw the same moment differently");
    }
    const total = FPS * (await pages[0]!.evaluate<number>("demo.duration"));
    await Promise.all(
      pages.map(async (page, worker) => {
        for (let i = worker; i < total; i += WORKERS) {
          await capture(page, i / FPS, framePath(i));
        }
      }),
    );
    const video = ["-framerate", String(FPS), "-i", join(frames, "%05d.png")];
    await mkdir(join(root, "site/media"), { recursive: true });
    await Promise.all([
      ffmpeg(
        video,
        "-c:v libx264 -preset slow -crf 20 -pix_fmt yuv420p -movflags +faststart",
        join(root, "site/media/jenkins-cli-demo.mp4"),
      ),
      ffmpeg(
        ["-i", framePath(POSTER_FRAME)],
        "-quality 90",
        join(root, "site/media/jenkins-cli-demo-poster.webp"),
      ),
      // GitHub plays an animated image in a README, but not a repository video.
      ffmpeg(
        video,
        "-vf fps=15,scale=1200:-1:flags=lanczos -c:v libwebp_anim -quality 80 -loop 0",
        join(root, "docs/media/jenkins-cli-demo.webp"),
      ),
    ]);
  }
} finally {
  await browser.close();
}
