// One isolated infinidysk for a test: the real server binary on a temp home with SQLite,
// and the built UI served in front of it. Nothing talks to a Usenet provider; a test that
// needs a provider check answers it itself (see `fixtures.ts`).

import { type ChildProcess, spawn } from "node:child_process";
import { mkdtemp, readFile, rm } from "node:fs/promises";
import { createServer, request, type Server } from "node:http";
import { type AddressInfo, createServer as netServer } from "node:net";
import { tmpdir } from "node:os";
import { extname, join, normalize, resolve, sep } from "node:path";
import { fileURLToPath } from "node:url";

const here = fileURLToPath(new URL(".", import.meta.url));
const DIST = resolve(here, "../dist");
/** `cargo build -p infinidysk` puts the server here; `INFINIDYSK_BIN` overrides it. */
const BIN = process.env.INFINIDYSK_BIN ?? resolve(here, "../../target/debug/infinidysk");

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
  stop: () => Promise<void>;
}

async function freePort(): Promise<number> {
  return new Promise((done, fail) => {
    const probe = netServer();
    probe.once("error", fail);
    probe.listen(0, "127.0.0.1", () => {
      const { port } = probe.address() as AddressInfo;
      probe.close(() => done(port));
    });
  });
}

async function ready(url: string, server: ChildProcess, log: () => string): Promise<void> {
  const deadline = Date.now() + 30_000;
  while (Date.now() < deadline) {
    if (server.exitCode !== null || server.signalCode !== null) throw new Error(`infinidysk exited early:\n${log()}`);
    try {
      if ((await fetch(`${url}/api/v1/auth`, { signal: AbortSignal.timeout(2_000) })).ok) return;
    } catch {
      // Not listening yet.
    }
    await new Promise((wait) => setTimeout(wait, 100));
  }
  throw new Error(`infinidysk did not answer within 30 s:\n${log()}`);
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

export async function startStack(): Promise<Stack> {
  const dir = await mkdtemp(join(tmpdir(), "infinidysk-e2e-"));
  const home = join(dir, "config");
  const backendPort = await freePort();
  let frontPort = await freePort();
  while (frontPort === backendPort) frontPort = await freePort();
  let output = "";
  const server = spawn(BIN, [], {
    env: {
      ...process.env,
      INFINIDYSK_CONFIG_DIR: home,
      INFINIDYSK_LISTEN: `127.0.0.1:${backendPort}`,
      INFINIDYSK__MOUNT__FUSE: "false",
      INFINIDYSK__MOUNT__DIR: join(dir, "mnt"),
    },
    stdio: ["ignore", "pipe", "pipe"],
  });
  // A missing binary is an `error` event, not an exit; keep it in the log that `ready` reports.
  server.on("error", (error) => {
    output += `${error.message}\n`;
  });
  for (const stream of [server.stdout, server.stderr]) {
    stream.on("data", (chunk: Buffer) => {
      output = (output + chunk.toString()).slice(-8000);
    });
  }
  const backend = `http://127.0.0.1:${backendPort}`;
  const web = front(backendPort);
  const stop = async () => {
    server.kill("SIGTERM");
    await new Promise((done) => {
      if (server.exitCode !== null || server.signalCode !== null) return done(null);
      const timer = setTimeout(() => server.kill("SIGKILL"), 5_000);
      server.once("exit", () => {
        clearTimeout(timer);
        done(null);
      });
    });
    web.close();
    await rm(dir, { recursive: true, force: true });
  };
  try {
    await ready(backend, server, () => output);
    await new Promise<void>((done, fail) => {
      web.once("error", fail);
      web.listen(frontPort, "127.0.0.1", done);
    });
  } catch (error) {
    await stop();
    throw error;
  }
  return { url: `http://127.0.0.1:${frontPort}`, backend, home, stop };
}
