// Orchestrates the spike's unattended measurement run: warmup -> steady
// (>=60s) -> scroll (10s) -> finalize (write results file via the Tauri
// host, then hard-exit). All timing is driven by a single rAF loop so the
// FPS samples and phase transitions share one clock.
//
// Durations are intentionally read from `import.meta.env` overrides so the
// PowerShell/bash measurement scripts can shorten them for smoke tests
// without editing source.

export type Phase = "warmup" | "steady" | "scroll" | "done";

export interface FrameSample {
  tSec: number;
  phase: Phase;
  fpsInstant: number;
  fpsAvg1s: number;
}

export interface RunResult {
  startedAtIso: string;
  finishedAtIso: string;
  durationsSec: { warmup: number; steady: number; scroll: number };
  samples: FrameSample[];
  medianFpsByPhase: Record<string, number>;
  userAgent: string;
  devicePixelRatio: number;
  viewport: { width: number; height: number };
}

type Listener = (state: {
  phase: Phase;
  elapsedSec: number;
  fpsInstant: number;
  fpsAvg1s: number;
}) => void;

function median(values: number[]): number {
  if (values.length === 0) return 0;
  const sorted = [...values].sort((a, b) => a - b);
  const mid = Math.floor(sorted.length / 2);
  return sorted.length % 2 === 0 ? (sorted[mid - 1] + sorted[mid]) / 2 : sorted[mid];
}

function envSeconds(key: string, fallback: number): number {
  const raw = (import.meta.env as Record<string, string | undefined>)[key];
  const n = raw ? Number(raw) : NaN;
  return Number.isFinite(n) && n > 0 ? n : fallback;
}

class MeasurementController {
  private listeners = new Set<Listener>();
  private frameTimes: number[] = [];
  private samples: FrameSample[] = [];
  private startedAt = 0;
  private startedAtIso = "";
  private phase: Phase = "warmup";
  private rafId = 0;
  private lastSampleSecondBucket = -1;
  private finalized = false;

  readonly durations = {
    warmup: envSeconds("VITE_SPIKE_WARMUP_SEC", 5),
    steady: envSeconds("VITE_SPIKE_STEADY_SEC", 60),
    scroll: envSeconds("VITE_SPIKE_SCROLL_SEC", 10),
  };

  subscribe(fn: Listener): () => void {
    this.listeners.add(fn);
    return () => this.listeners.delete(fn);
  }

  getPhase(): Phase {
    return this.phase;
  }

  start(): void {
    if (this.rafId) return;
    this.startedAt = performance.now();
    this.startedAtIso = new Date().toISOString();
    this.tick(this.startedAt);
  }

  private tick = (now: number): void => {
    this.frameTimes.push(now);
    // Keep only the last ~1s of frame timestamps for the moving average.
    const cutoff = now - 1000;
    while (this.frameTimes.length > 1 && this.frameTimes[0] < cutoff) {
      this.frameTimes.shift();
    }
    const fpsAvg1s = this.frameTimes.length > 1 ? this.frameTimes.length : 0;
    const prev = this.frameTimes[this.frameTimes.length - 2];
    const fpsInstant = prev ? 1000 / (now - prev) : fpsAvg1s;

    const elapsedSec = (now - this.startedAt) / 1000;
    const nextPhase = this.computePhase(elapsedSec);
    if (nextPhase !== this.phase) {
      this.phase = nextPhase;
    }

    const secondBucket = Math.floor(elapsedSec);
    if (secondBucket !== this.lastSampleSecondBucket && this.phase !== "done") {
      this.lastSampleSecondBucket = secondBucket;
      this.samples.push({ tSec: secondBucket, phase: this.phase, fpsInstant, fpsAvg1s });
    }

    for (const l of this.listeners) {
      l({ phase: this.phase, elapsedSec, fpsInstant, fpsAvg1s });
    }

    if (this.phase === "done") {
      if (!this.finalized) {
        this.finalized = true;
        void this.finalize();
      }
      return;
    }

    this.rafId = requestAnimationFrame(this.tick);
  };

  private computePhase(elapsedSec: number): Phase {
    const { warmup, steady, scroll } = this.durations;
    if (elapsedSec < warmup) return "warmup";
    if (elapsedSec < warmup + steady) return "steady";
    if (elapsedSec < warmup + steady + scroll) return "scroll";
    return "done";
  }

  private async finalize(): Promise<void> {
    const byPhase = new Map<string, number[]>();
    for (const s of this.samples) {
      const arr = byPhase.get(s.phase) ?? [];
      arr.push(s.fpsAvg1s);
      byPhase.set(s.phase, arr);
    }
    const medianFpsByPhase: Record<string, number> = {};
    for (const [phase, values] of byPhase) {
      medianFpsByPhase[phase] = Math.round(median(values) * 10) / 10;
    }

    const result: RunResult = {
      startedAtIso: this.startedAtIso,
      finishedAtIso: new Date().toISOString(),
      durationsSec: this.durations,
      samples: this.samples,
      medianFpsByPhase,
      userAgent: navigator.userAgent,
      devicePixelRatio: window.devicePixelRatio,
      viewport: { width: window.innerWidth, height: window.innerHeight },
    };

    // eslint-disable-next-line no-console
    console.log("[spike] run finished", result);

    // Note: Tauri v2 only injects `window.__TAURI__` when
    // `app.withGlobalTauri` is set (it isn't here), so `invoke` itself is
    // the Tauri-context check; it rejects harmlessly in plain-browser dev
    // mode (no host to write results to / exit).
    try {
      const { invoke } = await import("@tauri-apps/api/core");
      const path = await invoke<string>("finalize_run", { payload: JSON.stringify(result, null, 2) });
      // eslint-disable-next-line no-console
      console.log("[spike] results written to", path);
    } catch (err) {
      // eslint-disable-next-line no-console
      console.error("[spike] finalize_run invoke failed (expected in plain-browser dev mode)", err);
    }
  }
}

export const measurement = new MeasurementController();
