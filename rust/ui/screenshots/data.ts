// Made-up activity for the screenshots: a day of playback, imports and health checks, and two
// open streams. Shapes follow the API schema; only the numbers and names are invented.

const GB = 1e9;
const NOW = () => Date.now();

/** A smooth evening peak with a little noise that is the same on every run. */
function wave(i: number, n: number, seed: number): number {
  const day = Math.sin((i / n) * Math.PI * 2 - 2.2) * 0.5 + 0.5;
  const noise = (Math.sin(i * 12.9898 + seed) * 43758.5453) % 1;
  return Math.max(0, day * (0.7 + Math.abs(noise) * 0.6));
}

export function overviewPatch(real: { bucket_ms: number; window: { from: number; to: number } }) {
  const n = 96;
  const bucket = real.bucket_ms || 900_000;
  const end = NOW();
  const points = Array.from({ length: n }, (_, i) => {
    const play = wave(i, n, 1);
    const imp = wave(i + 30, n, 2) * 0.5;
    const health = 0.2 + wave(i + 60, n, 3) * 0.2;
    const stream_bytes = Math.round(play * 5.2 * GB);
    const queue_bytes = Math.round(imp * 2.1 * GB);
    const health_bytes = Math.round(health * 0.4 * GB);
    return {
      ts: end - (n - i) * bucket,
      cache_hits: Math.round(play * 900),
      cache_misses: Math.round(play * 120),
      checks: Math.round(health * 40),
      errors: i % 29 === 0 ? 2 : 0,
      fetched: stream_bytes + queue_bytes + health_bytes,
      health: health_bytes,
      health_bytes,
      import_failures: 0,
      imports: Math.round(imp * 6),
      missing: Math.round(play * 6),
      peak_bps: Math.round(play * 95e6),
      peak_fetch_bps: Math.round((play + imp) * 110e6),
      queue: queue_bytes,
      queue_bytes,
      reads: Math.round(play * 30),
      rescues: Math.round(play * 4),
      served: stream_bytes,
      stalls: i % 41 === 0 ? 1 : 0,
      stream: stream_bytes,
      stream_bytes,
      unhealthy: 0,
    };
  });
  const sum = (key: keyof (typeof points)[number]) => points.reduce((a, p) => a + (p[key] as number), 0);
  const totals = {
    cache_hits: sum("cache_hits"),
    cache_misses: sum("cache_misses"),
    failures: 3,
    fetched: sum("fetched"),
    first_byte_ms_avg: 184,
    healthy: sum("checks"),
    import_bytes: sum("queue_bytes"),
    import_failures: 0,
    import_ms: 5_400_000,
    import_retries: 2,
    imports: sum("imports"),
    inconclusive: 0,
    missing: sum("missing"),
    peak_fetch_bps: 112e6,
    read_ms: 41_000_000,
    reads: sum("reads"),
    repaired: 0,
    requests: 182_400,
    rescues: sum("rescues"),
    retrieved: sum("fetched"),
    seeks: 212,
    served: sum("served"),
    stall_ms: 3_200,
    stalls: sum("stalls"),
    trips: 0,
    unhealthy: 0,
  };
  return { points, totals, lifetime: totals, reads: [] as unknown[], top_reads: [] as unknown[] };
}

export function liveReads() {
  const opened = NOW();
  const read = (id: number, path: string, client: string, bps: number, position: number, size: number) => ({
    id,
    bps,
    budget_bytes: 96e6,
    client,
    delivery: "play",
    first_byte_ms: 210,
    handle: null,
    head: null,
    opened_at: opened - 1_800_000 - id * 600_000,
    path,
    pending: [],
    permit_wait_ms: 0,
    position,
    seeks: id,
    served: position,
    size,
    sources: [],
    stall_ms: 0,
    stalls: 0,
    traced: false,
    waiting_ms: null,
  });
  return [
    read(1, "/content/movies/Sample Feature (2025)/Sample Feature (2025).mkv", "Jellyfin", 38e6, 6.4 * GB, 18.2 * GB),
    read(2, "/content/movies/Another Sample (2024)/Another Sample (2024).mkv", "Plex", 12e6, 1.1 * GB, 4.6 * GB),
  ];
}
