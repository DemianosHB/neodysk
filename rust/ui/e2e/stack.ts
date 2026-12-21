// One isolated infinidysk for a test: the real server binary on its own folder inside the
// test's output folder, and the built UI served in front of it. Nothing here reaches a
// Usenet provider or a folder outside `dir`.
//
// The server's environment is a fixed list: nothing is inherited but `PATH`, so a developer's
// own `INFINIDYSK_*` variables (a real database URL, a real config folder) never reach a test,
// and a spec cannot add a variable. Config, mount, STRM, temp and home folders are all inside
// `dir`. FUSE and media analysis are off. The server binds port 0 on loopback; the harness
// reads the port from the child's own `listening` line, so it cannot get another process's
// port. A missing binary, or a `ui/dist` older than the UI source, fails with one line.

import { type ChildProcess, spawn } from "node:child_process";
import { createWriteStream, existsSync, mkdirSync, readdirSync, readFileSync, statSync } from "node:fs";
import { readFile } from "node:fs/promises";
import { createServer, request, type Server } from "node:http";
import { type AddressInfo } from "node:net";
import { extname, join, normalize, resolve, sep } from "node:path";
import { finished } from "node:stream/promises";
import { fileURLToPath } from "node:url";

const here = fileURLToPath(new URL(".", import.meta.url));
const REPO = resolve(here, "../..");
const DIST = resolve(here, "../dist");
/** `cargo build -p infinidysk` puts the server here; `INFINIDYSK_BIN` overrides it. */
const BIN = process.env.INFINIDYSK_BIN ?? resolve(here, "../../target/debug/infinidysk");
/** Both are shorter than the `stack` fixture's own limit, so this file reports the failure and cleans up. */
const READY_MS = 30_000;
const STOP_MS = 10_000;

const TYPES: Record<string, string> = {
  ".html": "text/html; charset=utf-8",
  ".js": "text/javascript; charset=utf-8",
  ".css": "text/css; charset=utf-8",
  ".svg": "image/svg+xml",
  ".json": "application/json",
  ".woff2": "font/woff2",
};
/** What the UI sends to the server instead of asking for a file. */
const PROXIED = ["/api", "/view", "/auth/oidc"];

export interface Stack {
  /** Where the browser goes: the UI, with the API behind the same origin. */
  url: string;
  /** The server's own address, for requests that skip the browser. */
  backend: string;
  /** The config folder the server runs on. */
  home: string;
  /** Everything the server printed. */
  logPath: string;
  /** Stops the server. Throws when the stop was not clean. */
  stop: () => Promise<void>;
}

const exited = (child: ChildProcess) => child.exitCode !== null || child.signalCode !== null;

// Every server this worker started and has not seen exit. A worker that ends early takes them
// with it. A worker that is killed outright runs no handler, so its servers stay: stop them by hand.
const running = new Set<ChildProcess>();
process.on("exit", () => {
  for (const child of running) child.kill("SIGKILL");
});

/**
 * The server's whole environment. Nothing is inherited but `PATH`, so a developer's own
 * `INFINIDYSK_*` variables (a real database URL, a real config folder) never reach a test.
 * There is no way for a spec to add a variable.
 */
function environment(dir: string): Record<string, string> {
  return {
    PATH: process.env.PATH ?? "",
    HOME: dir,
    TMPDIR: join(dir, "tmp"),
    NO_COLOR: "1",
    RUST_LOG: "info",
    RUST_BACKTRACE: "1",
    // One zone on every machine, so the times the server prints match the browser's.
    TZ: "UTC",
    INFINIDYSK_CONFIG_DIR: join(dir, "config"),
    // Port 0: the system picks a free port and the server logs it.
    INFINIDYSK_LISTEN: "127.0.0.1:0",
    // No FUSE mount, and every folder a setting names is inside `dir`.
    INFINIDYSK__MOUNT__FUSE: "false",
    INFINIDYSK__MOUNT__DIR: join(dir, "mnt"),
    INFINIDYSK__IMPORTS__STRM_DIR: join(dir, "strm"),
    // No media analysis: the same answer on every machine, with or without ffprobe installed.
    INFINIDYSK_FFPROBE: join(dir, "no-ffprobe"),
  };
}

let uiChecked = false;
/** The tests serve `ui/dist` from disk. Fails with one line when that build is missing or older than the UI source. */
function checkUiBuild(): void {
  if (uiChecked) return;
  const ui = join(REPO, "ui");
  const index = join(DIST, "index.html");
  // Without a build, `cargo build` puts a placeholder page there. That page loads no script.
  if (!existsSync(index) || !readFileSync(index, "utf8").includes('src="')) throw new Error('no UI build in ui/dist; run "npm run build" in ui/');
  const sources = ["src", "public"]
    .flatMap((folder) => readdirSync(join(ui, folder), { recursive: true, withFileTypes: true }))
    .filter((entry) => entry.isFile())
    .map((entry) => statSync(join(entry.parentPath, entry.name)).mtimeMs);
  const inputs = ["index.html", "vite.config.ts", "package-lock.json"].map((file) => statSync(join(ui, file)).mtimeMs);
  const newest = Math.max(...inputs, ...sources);
  if (newest > statSync(index).mtimeMs) throw new Error('ui/dist is older than the UI source; run "npm run build" in ui/');
  uiChecked = true;
}

/** True when `url` is this test's server: the admin API answers, without a redirect. */
async function answers(url: string): Promise<boolean> {
  try {
    const answer = await fetch(`${url}/api/v1/auth`, { redirect: "manual", signal: AbortSignal.timeout(2_000) });
    return answer.ok;
  } catch {
    return false;
  }
}

/** The server's address once it is ready; `null` when the server exited first. */
async function ready(child: ChildProcess, printed: () => string, logPath: string): Promise<string | null> {
  const deadline = Date.now() + READY_MS;
  while (Date.now() < deadline) {
    if (exited(child)) return null;
    // The port comes from this child's own output, so it cannot be another process's port.
    // The white space after the digits: a line that is only half read has no port yet.
    const port = /listening addr=127\.0\.0\.1:(\d+)\s/.exec(printed())?.[1];
    if (port && (await answers(`http://127.0.0.1:${port}`))) return `http://127.0.0.1:${port}`;
    await new Promise((wait) => setTimeout(wait, 50));
  }
  throw new Error(`the server was not ready within ${READY_MS / 1000} s; see ${logPath}`);
}

/** Stops the server. Returns what went wrong; `null` for a clean stop (it was running and exited with code 0). */
function stopChild(child: ChildProcess): Promise<string | null> {
  return new Promise((done) => {
    if (exited(child)) return done(`the server had already exited (code ${child.exitCode}, signal ${child.signalCode})`);
    let forced = false;
    const kill = setTimeout(() => {
      forced = true;
      child.kill("SIGKILL");
    }, STOP_MS);
    child.once("exit", (code, signal) => {
      clearTimeout(kill);
      if (forced) done(`the server did not stop within ${STOP_MS / 1000} s and was killed`);
      else done(code === 0 ? null : `the server exited with ${signal ? `signal ${signal}` : `code ${code}`}`);
    });
    child.kill("SIGTERM");
  });
}

function front(backendPort: number): Server {
  return createServer((req, res) => {
    const path = new URL(req.url ?? "/", "http://x").pathname;
    if (PROXIED.some((prefix) => path === prefix || path.startsWith(`${prefix}/`))) {
      const upstream = request(
        { host: "127.0.0.1", port: backendPort, path: req.url, method: req.method, headers: req.headers },
        (answer) => {
          res.writeHead(answer.statusCode ?? 502, answer.headers);
          answer.pipe(res);
        },
      );
      upstream.on("error", () => {
        res.writeHead(502).end();
      });
      req.pipe(upstream);
      return;
    }
    // A path inside `dist`, or the app itself for every client-side route.
    const file = normalize(join(DIST, path));
    const inside = file.startsWith(DIST + sep) && extname(file) !== "";
    void readFile(inside ? file : join(DIST, "index.html")).then(
      (raw) => {
        // The built page has relative URLs so it runs under any URL base; the server rewrites
        // them to the base it serves, which here is the root.
        const data = inside ? raw : Buffer.from(raw.toString("utf8").replaceAll('"./', '"/'));
        res.writeHead(200, { "content-type": (inside ? TYPES[extname(file)] : TYPES[".html"]) ?? "application/octet-stream" });
        res.end(data);
      },
      () => {
        res.writeHead(404).end();
      },
    );
  });
}

/** Starts the server on `dir`, which must be a folder only this test uses. */
export async function startStack(dir: string): Promise<Stack> {
  if (!existsSync(BIN)) throw new Error(`no server binary at ${BIN}; run "cargo build -p infinidysk" or set INFINIDYSK_BIN`);
  checkUiBuild();
  mkdirSync(join(dir, "tmp"), { recursive: true });
  const logPath = join(dir, "server.log");
  const out = createWriteStream(logPath);
  let printed = "";
  const child = spawn(BIN, [], { cwd: dir, env: environment(dir), stdio: ["ignore", "pipe", "pipe"] });
  running.add(child);
  child.once("exit", () => running.delete(child));
  // `close` comes after the child is gone and its output is read to the end, so the log is whole.
  const ended = new Promise<void>((done) => child.once("close", () => done()));
  const close = async () => {
    await ended;
    out.end();
    await finished(out);
  };
  // A binary that cannot be run reports `error` and never `spawn` or `exit`.
  const started = new Promise<Error | null>((done) => {
    child.once("spawn", () => done(null));
    child.once("error", done);
  });
  // A later `error`, for example a signal that could not be sent, must not end the worker.
  child.on("error", (error) => {
    if (!out.writableEnded) out.write(`${error.message}\n`);
  });
  for (const stream of [child.stdout, child.stderr]) {
    stream.on("data", (chunk: Buffer) => {
      // Only the start of the output is searched for the port.
      if (printed.length < 65_536) printed += chunk.toString();
    });
    stream.pipe(out, { end: false });
  }
  const failure = await started;
  if (failure) {
    running.delete(child);
    await close();
    throw new Error(`cannot run the server binary: ${failure.message}`);
  }
  let backend: string | null;
  try {
    backend = await ready(child, () => printed, logPath);
  } catch (error) {
    await stopChild(child);
    await close();
    throw error;
  }
  if (!backend) {
    await close();
    throw new Error(`the server exited during startup:\n${readFileSync(logPath, "utf8").slice(-4000)}`);
  }
  const web = front(Number(new URL(backend).port));
  try {
    // Port 0 here too: the system picks a free port and the harness reads it back.
    await new Promise<void>((done, fail) => {
      web.once("error", fail);
      web.listen(0, "127.0.0.1", done);
    });
  } catch (error) {
    await stopChild(child);
    await close();
    web.close();
    throw error;
  }
  const home = join(dir, "config");
  return {
    url: `http://127.0.0.1:${(web.address() as AddressInfo).port}`,
    backend,
    home,
    logPath,
    stop: async () => {
      const problem = await stopChild(child);
      await close();
      web.close();
      if (problem) throw new Error(`${problem}; see ${logPath}`);
    },
  };
}
