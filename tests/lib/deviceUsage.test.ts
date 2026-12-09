import { describe, expect, it } from "vitest";
import { summarizeDeviceUsage } from "@/lib/deviceUsage";

describe("summarizeDeviceUsage", () => {
  it("adds the daily usage from selected devices and respects the date and model filters", () => {
    const laptop = {
      date: "2026-12-03",
      app: "codex",
      model: "gpt",
      requests: 2,
      tokens: 100,
      costUsd: 0.25,
    };
    const desktop = { ...laptop, requests: 3, tokens: 200, costUsd: 0.5 };
    const rows = [
      laptop,
      desktop,
      { ...laptop, date: "2026-12-02" },
      { ...desktop, date: "2026-12-04" },
      { ...desktop, model: "other" },
      { ...desktop, app: "claude" },
    ];
    expect(
      summarizeDeviceUsage(rows, {
        since: "2026-12-03",
        until: "2026-12-03",
        app: "codex",
        model: "gpt",
      }),
    ).toEqual({
      totals: { requests: 5, tokens: 300, costUsd: 0.75 },
      days: [{ date: "2026-12-03", requests: 5, tokens: 300, costUsd: 0.75 }],
    });
    expect(summarizeDeviceUsage(rows, {}).days.map((day) => day.date)).toEqual([
      "2026-12-04",
      "2026-12-03",
      "2026-12-02",
    ]);
  });
});
