// State shared by the main window's pages. It lives above the pages so the live timeline survives
// switching tabs, and the caption/translation listeners are registered once.

import { api, errorText, on, translationState, type Caption, type Meeting, type Segment, type Settings, type TranslationState } from "./api";
import { setLang, t } from "./i18n.svelte";

export interface Entry {
  id: string;
  sequence: number;
  startMs: number;
  endMs: number;
  createdAt: string | null;
  text: string;
  translation: string | null;
  translationState: TranslationState;
  speaker: string | null;
}

class AppStore {
  version = $state("");
  settings = $state<Settings | null>(null);
  session = $state("Idle");
  keySet = $state(false);
  outputRoot = $state("");
  recovery = $state("");
  overlayVisible = $state(false);
  /** Meeting whose post-meeting correction is running (manual or automatic). */
  correcting = $state<string | null>(null);
  /** Shown in the main window's bottom bar; cleared after a while. */
  toast = $state<{ text: string; kind: "ok" | "warn" | "bad" } | null>(null);

  get running() {
    return this.session !== "Idle" && this.session !== "Completed" && this.session !== "Faulted";
  }

  async load() {
    const b = await api.bootstrap();
    this.version = b.version;
    this.settings = b.settings;
    this.session = b.session;
    this.keySet = b.keySet;
    this.outputRoot = b.outputRoot;
    this.recovery = b.recovery;
    setLang(b.settings.UiLanguage);
    this.overlayVisible = await api.overlayVisible();
    this.correcting = await api.correctionRunning();
    if (b.live) {
      await timeline.load(b.live.id);
    } else if (b.settings.LoadRecentOnStartup) {
      const recent = await api.recentMeetings(1);
      if (recent[0]) await timeline.load(recent[0].id);
    }
    await history.refresh();
  }

  /** Saves a changed copy of the settings (the backend broadcasts `settings-changed`). */
  async update(change: Partial<Settings>) {
    if (!this.settings) return;
    const next = { ...this.settings, ...change } as Settings;
    await api.saveSettings(next);
    this.settings = next;
  }

  notify(text: string, kind: "ok" | "warn" | "bad" = "ok") {
    this.toast = { text, kind };
    const current = this.toast;
    setTimeout(() => {
      if (this.toast === current) this.toast = null;
    }, kind === "bad" ? 8000 : 4000);
  }

  fail(e: unknown) {
    this.notify(errorText(e), "bad");
  }
}

class TimelineStore {
  meeting = $state<Meeting | null>(null);
  entries = $state<Entry[]>([]);
  partial = $state("");
  /** True while a partial event is the latest caption, including an empty API partial. */
  partialActive = $state(false);
  partialSpeaker = $state<string | null>(null);
  loading = $state(false);

  get isLive() {
    return this.meeting?.isLive ?? false;
  }

  beginLive(meeting: Meeting) {
    this.meeting = meeting;
    this.entries = [];
    this.partial = "";
    this.partialActive = false;
    this.partialSpeaker = null;
  }

  caption(c: Caption) {
    if (c.kind === "partial") {
      this.partial = c.text;
      this.partialActive = true;
      this.partialSpeaker = c.speaker ?? null;
      return;
    }
    this.partial = "";
    this.partialActive = false;
    this.partialSpeaker = null;
    if (!c.text.trim() || !c.segmentId) return;
    this.entries.push({
      id: c.segmentId,
      sequence: this.entries.length + 1,
      startMs: c.startMs,
      endMs: c.endMs,
      createdAt: c.createdAt,
      text: c.text,
      translation: null,
      translationState: c.translating ? "translating" : "none",
      speaker: c.speaker ?? null,
    });
    if (this.meeting) this.meeting.segmentCount = this.entries.length;
  }

  translation(segmentId: string, state: string, text: string | null) {
    const entry = this.entries.find((e) => e.id === segmentId);
    if (!entry) return;
    if (text) entry.translation = text;
    entry.translationState = translationState(state);
  }

  async load(sessionId: string) {
    this.loading = true;
    try {
      const detail = await api.meetingDetail(sessionId);
      this.meeting = detail.meeting;
      this.entries = detail.segments.map((s: Segment) => ({ ...s, speaker: s.speaker ?? null }));
      this.partial = "";
      this.partialActive = false;
      this.partialSpeaker = null;
    } finally {
      this.loading = false;
    }
  }

  clear() {
    this.meeting = null;
    this.entries = [];
    this.partial = "";
    this.partialActive = false;
    this.partialSpeaker = null;
  }
}

class HistoryStore {
  meetings = $state<Meeting[]>([]);
  loading = $state(false);
  error = $state("");

  async refresh() {
    this.loading = true;
    this.error = "";
    try {
      this.meetings = await api.recentMeetings(50);
    } catch (e) {
      this.error = errorText(e);
    } finally {
      this.loading = false;
    }
  }
}

export const app = new AppStore();
export const timeline = new TimelineStore();
export const history = new HistoryStore();

/** Registers the main window's event listeners; returns the cleanup. */
export function connect(): () => void {
  const stops = [
    on("caption", (c) => {
      if (timeline.isLive) timeline.caption(c);
    }),
    on("translation", (e) => timeline.translation(e.segmentId, e.state, e.translation)),
    on("session", (s) => (app.session = s)),
    on("meeting", (m) => {
      if (m.isLive) {
        timeline.beginLive(m);
      } else {
        if (timeline.meeting?.id === m.id) timeline.meeting = m;
        history.refresh();
      }
    }),
    on("meeting-deleted", (id) => {
      if (timeline.meeting?.id === id) timeline.clear();
      history.refresh();
    }),
    on("session-fault", (message) => app.notify(message, "bad")),
    on("settings-changed", (s) => {
      app.settings = s;
      setLang(s.UiLanguage);
    }),
    on("overlay-visible", (v) => (app.overlayVisible = v)),
    on("correction", (c) => {
      app.correcting = c.state === "running" ? c.sessionId : null;
      if (c.state === "running") app.notify(t("Correction.Running"));
      else if (c.state === "done") app.notify(t("Correction.Completed"));
      else if (c.state === "cancelled") app.notify(t("Correction.Cancelled"), "warn");
      else app.notify(`${t("Correction.Failed")} ${c.error}`, "bad");
    }),
  ];
  return () => stops.forEach((stop) => stop());
}
