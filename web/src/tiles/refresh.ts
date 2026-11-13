export const LIVE_REFRESH_MS = 2000;

/**
 * Data version for live layers. While live mode is on, the version is bumped every
 * `intervalMs`; tile cache keys include it, so a bump invalidates every tile.
 */
export class RefreshClock {
  private timer: ReturnType<typeof setInterval> | null = null;
  private listeners = new Set<(version: number) => void>();
  version = 0;

  constructor(readonly intervalMs = LIVE_REFRESH_MS) {}

  get live(): boolean {
    return this.timer !== null;
  }

  setLive(on: boolean): void {
    if (on === this.live) return;
    if (on) {
      this.timer = setInterval(() => this.bump(), this.intervalMs);
    } else {
      clearInterval(this.timer!);
      this.timer = null;
    }
  }

  /** Force a new version now (e.g. when a query parameter changes). */
  bump(): void {
    this.version++;
    for (const l of this.listeners) l(this.version);
  }

  onChange(listener: (version: number) => void): () => void {
    this.listeners.add(listener);
    return () => this.listeners.delete(listener);
  }
}
