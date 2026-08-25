import { describe, expect, it } from "vitest";
import {
  activeSegmentsOf,
  formatBytes,
  formatEta,
  isInProgressTask,
  mergeTask,
  normalizeTask,
  progressOf,
  progressOfSegment,
} from "./App";
import type { DownloadTask } from "./types";

function task(overrides: Partial<DownloadTask> = {}): DownloadTask {
  return {
    id: "task-1",
    url: "https://example.com/file.zip",
    file_name: "file.zip",
    save_dir: "C:\\Downloads",
    temp_dir: "C:\\Downloads\\.temp",
    status: "downloading",
    total_bytes: 1_000,
    downloaded_bytes: 250,
    connections: 2,
    connection_mode: "manual",
    supports_range: true,
    etag: null,
    last_modified: null,
    error: null,
    speed_bps: 0,
    eta_seconds: null,
    segments: [],
    created_at: "2026-01-01T00:00:00Z",
    updated_at: "2026-01-01T00:00:00Z",
    ...overrides,
  };
}

describe("download task helpers", () => {
  it("formats byte values with binary units", () => {
    expect(formatBytes(null)).toContain("未知");
    expect(formatBytes(0)).toBe("0 B");
    expect(formatBytes(1024)).toBe("1.00 KB");
    expect(formatBytes(1024 * 1024)).toBe("1.00 MB");
  });

  it("calculates task and segment progress and caps it at 100%", () => {
    expect(progressOf(task())).toBe(25);
    expect(progressOf(task({ total_bytes: null, downloaded_bytes: 999 }))).toBe(0);
    expect(progressOf(task({ downloaded_bytes: 2_000 }))).toBe(100);
    expect(progressOfSegment({ index: 0, start: 0, end: 99, downloaded: 50, completed: false, status: "downloading" })).toBe(50);
    expect(progressOfSegment({ index: 0, start: 0, end: 0, downloaded: 4, completed: false, status: "downloading" })).toBe(100);
  });

  it("recognizes active tasks and active segments", () => {
    expect(isInProgressTask(task({ status: "paused" }))).toBe(true);
    expect(isInProgressTask(task({ status: "completed" }))).toBe(false);
    expect(activeSegmentsOf(task({
      segments: [
        { index: 0, start: 0, end: 9, downloaded: 5, completed: false, status: "downloading" },
        { index: 1, start: 10, end: 19, downloaded: 10, completed: true, status: "completed" },
      ],
    }))).toBe(1);
    expect(activeSegmentsOf(task({
      status: "downloading",
      segments: [
        { index: 0, start: 0, end: 9, downloaded: 0, completed: false, status: "waiting" },
        { index: 1, start: 10, end: 19, downloaded: 10, completed: true, status: "completed" },
      ],
    }))).toBe(1);
  });

  it("normalizes Rust snake_case and legacy camelCase task fields", () => {
    const normalized = normalizeTask(task({
      total_bytes: undefined,
      downloaded_bytes: 42,
      speed_bps: undefined,
      eta_seconds: undefined,
      segments: [{ index: 0, start: 0, end: 9, downloaded: 2, completed: false, status: "unexpected" } as unknown as DownloadTask["segments"][number]],
      ...( { totalBytes: 100, speedBps: 12, etaSeconds: 8 } as unknown as Partial<DownloadTask>),
    }));

    expect(normalized.total_bytes).toBe(100);
    expect(normalized.speed_bps).toBe(12);
    expect(normalized.eta_seconds).toBe(8);
    expect(normalized.segments[0].status).toBe("waiting");
  });

  it("keeps newer local state and adds incoming tasks", () => {
    const current = task({ updated_at: "2026-01-02T00:00:00Z" });
    const stale = task({ downloaded_bytes: 10, updated_at: "2026-01-01T00:00:00Z" });
    const added = task({ id: "task-2", status: "waiting", updated_at: "2026-01-03T00:00:00Z" });
    const merged = mergeTask([current], [stale, added]);

    expect(merged).toHaveLength(2);
    expect(merged.find((item) => item.id === "task-1")?.downloaded_bytes).toBe(250);
    expect(merged.find((item) => item.id === "task-2")?.status).toBe("waiting");
  });

  it("does not let an uninitialized start response hide segment progress", () => {
    const segmented = task({
      updated_at: "2026-01-01T00:00:00Z",
      segments: [{ index: 0, start: 0, end: 499, downloaded: 1, completed: false, status: "downloading" }],
    });
    const uninitialized = task({ updated_at: "2026-01-02T00:00:00Z", segments: [] });
    const merged = mergeTask([segmented], [uninitialized]);

    expect(merged[0].segments).toHaveLength(1);
  });

  it("reconstructs segment display for legacy range tasks", () => {
    const normalized = normalizeTask(task({
      status: "downloading",
      total_bytes: 1_000,
      downloaded_bytes: 0,
      connections: 4,
      supports_range: true,
      segments: [],
    }));

    expect(normalized.segments).toHaveLength(4);
    expect(normalized.segments.every((segment) => segment.status === "downloading")).toBe(true);
    expect(normalized.segments[0].start).toBe(0);
    expect(normalized.segments[3].end).toBe(999);
  });

  it("inherits active status for legacy segments without status fields", () => {
    const normalized = normalizeTask(task({
      status: "downloading",
      segments: [{ index: 0, start: 0, end: 99, downloaded: 10, completed: false } as DownloadTask["segments"][number]],
    }));

    expect(normalized.segments[0].status).toBe("downloading");
  });

  it("converts legacy waiting segments while the task is downloading", () => {
    const normalized = normalizeTask(task({
      status: "downloading",
      segments: [{ index: 0, start: 0, end: 99, downloaded: 10, completed: false, status: "waiting" }],
    }));

    expect(normalized.segments[0].status).toBe("downloading");
  });

  it("does not let same-second stale progress reset the task", () => {
    const current = task({ downloaded_bytes: 250, updated_at: "2026-01-01T00:00:00Z" });
    const stale = task({ downloaded_bytes: 0, updated_at: "2026-01-01T00:00:00Z" });
    const merged = mergeTask([current], [stale]);

    expect(merged[0].downloaded_bytes).toBe(250);
  });

  it("formats ETA for unknown, seconds, and minutes", () => {
    expect(formatEta(null)).toContain("计算");
    expect(formatEta(0)).toContain("1");
    expect(formatEta(125)).toContain("2");
  });
});
