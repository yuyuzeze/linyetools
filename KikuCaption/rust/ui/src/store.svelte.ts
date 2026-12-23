// State shared by the main window's pages. It lives above the pages so the live timeline survives
// switching tabs, and the caption/translation listeners are registered once.

import { api, errorText, on, translationState, type Caption, type Meeting, type Segment, type SegmentChange, type Settings, type TranslationState, type VoiceStatus } from "./api";
import { setLang } from "./i18n.svelte";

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
  /** Shown in the main window's bottom bar; cleared after a while. */
  toast = $state<{ text: string; kind: "ok" | "warn" | "bad" } | null>(null);
  /** Latest push-to-talk status. Null until a status call or a `voice` event succeeds. */
  voice = $state<VoiceStatus | null>(null);
  /** Spotlight search. Ctrl+F in the main window; not a system-wide hotkey. */
  searchOpen = $state(false);
  /** Bumped on every open so the box refocuses when it is already open. */
  searchNonce = $state(0);

  openSearch() {
    this.searchOpen = true;
    this.searchNonce += 1;
  }

  closeSearch() {
    this.searchOpen = false;
  }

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
    if (b.live) {
      await timeline.load(b.live.id);
    }
    await history.refresh();
    await this.refreshVoice();
  }

  /** Reads the voice session when it is enabled. Errors are ignored (the `voice` event follows). */
  async refreshVoice() {
    if (!this.settings?.VoiceEnabled) {
      this.voice = null;
      return;
    }
    try {
      this.voice = await api.voiceStatus();
    } catch {
      // The next `voice` event updates it.
    }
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
  /** Display names for the open meeting (`S1` → 张三). Labels on the captions stay S1/S2. */
  speakerNames = $state<Record<string, string>>({});
  loading = $state(false);
  /** Main card view: captions (timeline) or minutes. */
  view = $state<"captions" | "minutes">("captions");
  /** A jump request from the minutes: the timeline scrolls to and highlights this time. */
  focus = $state<{ ms: number; n: number } | null>(null);

  /** Switches to the captions and scrolls to the line at `ms`. */
  jump(ms: number) {
    this.view = "captions";
    this.focus = { ms, n: (this.focus?.n ?? 0) + 1 };
  }

  get isLive() {
    return this.meeting?.isLive ?? false;
  }

  beginLive(meeting: Meeting) {
    this.meeting = meeting;
    this.entries = [];
    this.partial = "";
    this.partialActive = false;
    this.partialSpeaker = null;
    this.speakerNames = {};
    void this.loadNames(meeting.id);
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
    if (c.kind === "extend") {
      const entry = this.entries.find((e) => e.id === c.segmentId);
      if (entry) {
        entry.text = c.text;
        entry.endMs = c.endMs;
      }
      return;
    }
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
    this.speakerNames = {};
    try {
      const detail = await api.meetingDetail(sessionId);
      this.meeting = detail.meeting;
      this.entries = detail.segments.map((s: Segment) => ({ ...s, speaker: s.speaker ?? null }));
      this.partial = "";
      this.partialActive = false;
      this.partialSpeaker = null;
      await this.loadNames(sessionId);
    } finally {
      this.loading = false;
    }
  }

  async loadNames(sessionId: string) {
    try {
      const names = await api.speakerNames(sessionId);
      if (this.meeting?.id === sessionId) this.speakerNames = names;
    } catch (e) {
      if (this.meeting?.id === sessionId) {
        this.speakerNames = {};
        app.fail(e);
      }
    }
  }

  /** `name` null restores the default label. Applies to every line with that label. */
  async rename(label: string, name: string | null) {
    const meeting = this.meeting;
    if (!meeting) return;
    const next = { ...this.speakerNames };
    const trimmed = name?.trim() ?? "";
    if (trimmed) next[label] = trimmed;
    else delete next[label];
    try {
      const saved = await api.setSpeakerNames(meeting.id, next);
      if (this.meeting?.id === meeting.id) this.speakerNames = saved;
    } catch (e) {
      app.fail(e);
    }
  }

  /** Moves one line to another speaker label. */
  async setLineSpeaker(entry: Entry, label: string) {
    const meeting = this.meeting;
    if (!meeting || entry.speaker === label) return;
    try {
      await api.setSegmentSpeaker(meeting.id, entry.id, label);
      this.applyChange({ sessionId: meeting.id, segmentId: entry.id, speaker: label, deleted: false });
    } catch (e) {
      app.fail(e);
    }
  }

  /** Deletes one line from the meeting. */
  async deleteLine(entry: Entry) {
    const meeting = this.meeting;
    if (!meeting) return;
    try {
      await api.deleteSegment(meeting.id, entry.id);
      this.applyChange({ sessionId: meeting.id, segmentId: entry.id, speaker: null, deleted: true });
    } catch (e) {
      app.fail(e);
    }
  }

  applyChange(c: SegmentChange) {
    if (this.meeting?.id !== c.sessionId) return;
    if (c.deleted) {
      const before = this.entries.length;
      this.entries = this.entries.filter((e) => e.id !== c.segmentId);
      if (this.entries.length !== before) this.meeting.segmentCount = this.entries.length;
      return;
    }
    const entry = this.entries.find((e) => e.id === c.segmentId);
    if (entry) entry.speaker = c.speaker;
  }

  clear() {
    this.meeting = null;
    this.entries = [];
    this.partial = "";
    this.partialActive = false;
    this.partialSpeaker = null;
    this.speakerNames = {};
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
    on("speaker-names-changed", (id) => {
      if (timeline.meeting?.id === id) void timeline.loadNames(id);
    }),
    on("segment-changed", (c) => {
      timeline.applyChange(c);
      history.refresh();
    }),
    on("session-fault", (message) => app.notify(message, "bad")),
    on("settings-changed", (s) => {
      const wasEnabled = app.settings?.VoiceEnabled;
      app.settings = s;
      setLang(s.UiLanguage);
      if (s.VoiceEnabled && !wasEnabled) app.refreshVoice();
      if (!s.VoiceEnabled) app.voice = null;
    }),
    on("overlay-visible", (v) => (app.overlayVisible = v)),
    on("voice", (v) => (app.voice = v)),
  ];
  return () => stops.forEach((stop) => stop());
}
