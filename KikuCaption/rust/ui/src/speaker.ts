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

/** Stable id the voice runtime writes for interpreted lines (voice.rs `VOICE_SPEAKER_ID`). The three literals are already-localized fallbacks. */
const VOICE_ME = new Set(["voice-me", "我（同传）", "自分（通訳）", "Me (interpreted)"]);

/** Custom display name for this meeting, or null when the label should stay the default. */
export function speakerName(label: string | null | undefined, names: Record<string, string> | null | undefined): string | null {
  if (!label || !names) return null;
  const custom = names[label]?.trim();
  return custom ? custom : null;
}

/** "S1" → 说话人1 / Speaker 1 / 話者1. The interpreted-self label is localized. Other labels are shown as stored. */
export function speakerLabel(label: string | null | undefined): string {
  if (!label) return "";
  if (VOICE_ME.has(label.trim())) return t("Voice.SpeakerMe");
  const n = speakerNumber(label);
  return n == null ? label : t("Speaker.Label", n);
}
