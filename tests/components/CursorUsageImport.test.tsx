import { QueryClientProvider } from "@tanstack/react-query";
import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { http, HttpResponse } from "msw";
import { expect, it, vi } from "vitest";
import { CursorUsageImport } from "@/components/usage/CursorUsageImport";
import { server } from "../msw/server";
import { createTestQueryClient } from "../utils/testQueryClient";

it("sends a selected Cursor CSV for import and reports completion", async () => {
  const csv =
    "Date,Model,Input Tokens,Output Tokens,Cost\n2026-11-01T10:00:00Z,composer-2,10,5,Included\n";
  const requestBodies: unknown[] = [];
  const afterImport = vi.fn();
  server.use(
    http.post(
      "http://tauri.local/import_cursor_usage_csv",
      async ({ request }) => {
        requestBodies.push(await request.json());
        return HttpResponse.json({ imported: 1, duplicates: 0 });
      },
    ),
  );
  const file = new File([csv], "cursor-usage.csv", { type: "text/csv" });
  Object.defineProperty(file, "arrayBuffer", {
    value: async () => new TextEncoder().encode(csv).buffer,
  });

  render(
    <QueryClientProvider client={createTestQueryClient()}>
      <CursorUsageImport onImported={afterImport} />
    </QueryClientProvider>,
  );
  await userEvent
    .setup()
    .upload(screen.getByLabelText("usage.cursor.import"), file);

  expect(await screen.findByRole("status")).toHaveTextContent(
    "usage.cursor.result",
  );
  expect(requestBodies).toEqual([{ csv }]);
  expect(afterImport).toHaveBeenCalledOnce();
});
