import { t } from "./i18n.svelte";

/** One colour per speaker number, wrapping after eight. S1 is always the first. */
const COLORS = ["#1f7a4d", "#1d5fa8", "#b8611a", "#7a3e8a", "#b33b4a", "#0e7c86", "#6a7a1f", "#8a5a12"];

/** "S1" → 1. Anything else has no number. */
export function speakerNumber(label: string | null | undefined): number | null {
  if (!label) return null;
  const match = /^S(\d+)$/i.exec(label.trim());
  if (!match) return null;
  const n = Number(match[1]);
  return n > 0 ? n : null;
}

export function speakerColor(label: string | null | undefined): string {
  const n = speakerNumber(label);
  return COLORS[n == null ? 0 : (n - 1) % COLORS.length];
}

/** "S1" → 说话人1 / Speaker 1 / 話者1. Other labels are shown as stored. */
export function speakerLabel(label: string | null | undefined): string {
  if (!label) return "";
  const n = speakerNumber(label);
  return n == null ? label : t("Speaker.Label", n);
}
