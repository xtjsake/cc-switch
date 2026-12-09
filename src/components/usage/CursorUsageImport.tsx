import { useId, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { Loader2 } from "lucide-react";
import { Button } from "@/components/ui/button";
import { usageApi } from "@/lib/api/usage";
import { CursorUsageSync } from "./CursorUsageSync";

const MAX_CSV_BYTES = 8 * 1024 * 1024;

export function CursorUsageImport({ onImported }: { onImported: () => void }) {
  const { t } = useTranslation();
  const inputRef = useRef<HTMLInputElement>(null);
  const descriptionId = useId();
  const pendingRef = useRef(false);
  const [pending, setPending] = useState(false);
  const [feedback, setFeedback] = useState<{ text: string; error: boolean }>();

  async function importFile(file: File) {
    if (pendingRef.current) return;
    if (file.size > MAX_CSV_BYTES) {
      setFeedback({ text: t("usage.cursor.tooLarge"), error: true });
      return;
    }
    pendingRef.current = true;
    setPending(true);
    setFeedback(undefined);
    try {
      const bytes = await file.arrayBuffer();
      const csv = new TextDecoder("utf-8", { fatal: true }).decode(bytes);
      const result = await usageApi.importCursorCsv(csv);
      setFeedback({
        text: t("usage.cursor.result", result),
        error: false,
      });
      if (result.imported > 0 || result.duplicates > 0) onImported();
    } catch (error) {
      setFeedback({ text: String(error), error: true });
    } finally {
      pendingRef.current = false;
      setPending(false);
    }
  }

  return (
    <section className="flex flex-col gap-2 px-4 py-3.5">
      <h4 className="m-0 text-strong font-semibold text-fg-1">Cursor</h4>
      <CursorUsageSync onSynced={onImported} />
      <div className="mt-1 flex items-center justify-between gap-3 border-t border-border pt-3">
        <p id={descriptionId} className="m-0 text-caption text-fg-2">
          {t("usage.cursor.instructions")}
        </p>
        <input
          ref={inputRef}
          type="file"
          accept=".csv,text/csv"
          aria-label={t("usage.cursor.import")}
          className="hidden"
          onChange={(event) => {
            const file = event.currentTarget.files?.[0];
            event.currentTarget.value = "";
            if (file) void importFile(file);
          }}
        />
        <Button
          type="button"
          variant="neutral"
          size="compact"
          aria-describedby={descriptionId}
          disabled={pending}
          onClick={() => inputRef.current?.click()}
        >
          {pending && (
            <Loader2
              aria-hidden="true"
              className="h-4 w-4 motion-safe:animate-spin"
            />
          )}
          {t("usage.cursor.import")}
        </Button>
      </div>
      {feedback && (
        <p
          role={feedback.error ? "alert" : "status"}
          className={
            feedback.error
              ? "m-0 break-words text-body text-danger"
              : "m-0 text-body text-fg-2"
          }
        >
          {feedback.text}
        </p>
      )}
    </section>
  );
}
