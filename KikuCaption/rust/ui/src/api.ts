// Typed wrappers over the Tauri commands in crates/kiku-app/src/commands.rs.

import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";

/** How realtime captions are produced. Stored in settings.json as `CaptionMode`. */
export type CaptionMode = "LocalCtc" | "LlmApi";

/** settings.json (PascalCase, the format existing user data already uses). Only the fields the UI edits are typed. */
export interface Settings {
  OutputDirectory: string | null;
  RecognitionLanguage: string;
  /** `LocalCtc` (local models) or `LlmApi` (cloud API: streaming or segmented recognition). */
  CaptionMode: CaptionMode;
  /** Component catalog id of the Japanese local model (older builds read it; the local model now follows `LocalRecognitionLanguage`). */
  LocalAsrModel: string;
  /** Local caption language: `ja` (default), `en` or `zh`. Each has its own model. */
  LocalRecognitionLanguage: string;
  /** Local voiceprint labels ("S1", "S2", …) in both caption modes. */
  SpeakerLabels: boolean;
  /** Remember named speakers' voiceprints on this PC. Off by default. */
  RememberSpeakerVoices: boolean;
  FFmpegPath: string | null;
  CaptureType: string;
  CaptureTarget: string | null;
  FrameRate: number;
  RecordSystemAudio: boolean;
  RecordMicrophone: boolean;
  MicrophoneDeviceId: string | null;
  CloseToTray: boolean;
  EnableSpeechRecognition: boolean;
  /** Output language of the meeting minutes (zh / ja / en); null follows the UI language. */
  SummaryOutputLanguage: string | null;
  /** 滚动生成纪要 while a meeting runs. */
  MinutesRolling: boolean;
  /** The one-time notice about sending meeting text to the cloud API was dismissed. */
  MinutesPrivacyAck: boolean;
  /** Last meeting type from the start dialog: `single` | `group`. */
  MeetingType: string;
  TranslationEnabled: boolean;
  SentenceSplitEnabled: boolean;
  SubtitleFontSize: number;
  SubtitleOpacity: number;
  ClickThrough: boolean;
  AutoScroll: boolean;
  UiLanguage: string;
  DefaultShowOverlay: boolean;
  SubtitleFontFamily: string;
  SubtitleMaxLines: number;
  SubtitleTopmost: boolean;
  SubtitleShowOriginal: boolean;
  SubtitleShowTranslation: boolean;
  SubtitleOriginalColor: string;
  SubtitleTranslationColor: string;
  SubtitlePartialOpacity: number;
  /** The in-app install step is done. The VB-CABLE driver is detected separately. */
  VoiceInstalled: boolean;
  VoiceEnabled: boolean;
  VoiceHotkey: string;
  VoiceSourceLanguage: string;
  VoiceTargetLanguage: string;
  VoiceMicrophoneDeviceId: string;
  VoiceOutputDeviceId: string;
  VoiceMonitorDeviceId: string;
  VoiceMonitorVolume: number;
  VoicePassthrough: boolean;
  VoiceWriteToCaptions: boolean;
  VoicePreRollMs: number;
  VoiceMinHoldMs: number;
  VoiceMaxHoldSeconds: number;
  [key: string]: unknown;
}

/** A person remembered across meetings (`voiceprints.bin`). */
export interface VoiceprintInfo {
  name: string;
  updatedAtMs: number;
  meetingCount: number;
}

export interface Meeting {
  id: string;
  startedAt: string;
  endedAt: string | null;
  language: string;
  directory: string;
  recordingPath: string | null;
  hasRecording: boolean;
  state: string;
  segmentCount: number;
  summaryExists: boolean;
  summaryPath: string;
  translationEnabled: boolean;
  translationTarget: string | null;
  isLive: boolean;
}

export type TranslationState = "none" | "translating" | "translated" | "failed";

export interface Segment {
  id: string;
  sequence: number;
  startMs: number;
  endMs: number;
  createdAt: string;
  text: string;
  translation: string | null;
  translationState: TranslationState;
  /** "S1", "S2", … when speaker labels are on. */
  speaker?: string | null;
}

export interface Caption {
  /** `extend`: a fragment was joined to the line `segmentId`; `text` is its whole new text. */
  kind: "partial" | "final" | "extend";
  text: string;
  segmentId: string | null;
  startMs: number;
  endMs: number;
  createdAt: string | null;
  translating: boolean;
  /** "S1", "S2", … when the line has a speaker. */
  speaker?: string | null;
}

export interface TranslationEvent {
  segmentId: string;
  state: string;
  translation: string | null;
  error: string;
}

export interface Bootstrap {
  version: string;
  settings: Settings;
  session: string;
  live: Meeting | null;
  keySet: boolean;
  outputRoot: string;
  recovery: string;
}

export interface DependencyCheck {
  kind: string;
  name: string;
  status: "Ok" | "Warning" | "Missing" | "Error";
  detectedVersion: string | null;
  detail: string | null;
  messageCode: string | null;
  resolvedPath: string | null;
  isRequired: boolean;
  skipped: boolean;
}

/** One catalog entry from `model_status` (camelCase). `which` for download is `componentId`. */
export interface ModelStatus {
  componentId: string;
  kind: "LocalAsrModel" | "VadModel" | "SpeakerModel" | string;
  nameKey: string;
  installed: boolean;
  sizeBytes: number;
  totalBytes: number;
  path: string | null;
  /** `None` | `StructureVerified` (present, size differs) | `Verified` (pinned size). */
  verificationLevel: string;
  /** Local recognition language of a recognition model (`ja`, `en`, `zh`). */
  language?: string | null;
  /** Dictionary hotwords bias this recognition model's decoding. */
  supportsHotwords?: boolean;
}

/** Local caption languages, in UI order. Each has one model in the catalog. */
export const LOCAL_LANGUAGES = ["ja", "en", "zh"] as const;

/** The stored local language, or `ja` for anything else (same rule as the backend). */
export function localLanguage(value: unknown): string {
  const v = typeof value === "string" ? value.trim().toLowerCase().split(/[-_]/)[0] : "";
  return (LOCAL_LANGUAGES as readonly string[]).includes(v) ? v : "ja";
}

export interface InstallProgress {
  phaseKey: string;
  completedBytes: number;
  totalBytes: number | null;
}

export interface PreflightReport {
  checks: Array<{ name: string; severity: "Pass" | "Warn" | "Block" | "Skip"; detail: string }>;
  recordingAvailable: boolean;
  translationAvailable: boolean;
}

export interface CaptureDevice {
  id: string;
  name: string;
  isDefaultCommunications: boolean;
}

export interface Devices {
  output: { name: string; isActive: boolean } | null;
  inputs: CaptureDevice[];
  windows: Array<{ handle: number; title: string }>;
}

/** A playback endpoint from `render_devices`. */
export interface RenderDevice {
  id: string;
  name: string;
  isDefault: boolean;
  isVbCable: boolean;
}

/** `voice_setup_status`. `providerMessage` is a stable code when the provider is not ready. */
export interface VoiceSetupStatus {
  installed: boolean;
  enabled: boolean;
  vbCableInstalled: boolean;
  vbCableDeviceName: string | null;
  cableOutputPresent: boolean;
  providerReady: boolean;
  providerMessage: string | null;
}

export type VoiceRunState = "disabled" | "idle" | "recording" | "translating" | "playing";

/** Payload of the `voice` event and of `voice_status` / `voice_enable` / `voice_disable` / `voice_reload`. */
export interface VoiceStatus {
  state: VoiceRunState;
  queueLen: number;
  hotkeyOk: boolean;
  hotkeyError?: string;
  outputDevice?: string;
  passthrough: boolean;
  last?: { sourceText: string; translatedText: string; latencyMs: number };
  error?: string;
}

/** A monitor or window the start dialog can show as a thumbnail. */
export interface CapturePreview {
  kind: "screen" | "window";
  /** `desktop`, `display:\\.\DISPLAY1`, or a window title. */
  id: string;
  title: string;
  primary: boolean;
  desktop: boolean;
  width: number;
  height: number;
  /** `data:image/png;base64,...` while the grab is still loading or failed. */
  thumbnail: string | null;
}

/** A known misrecognition kept as a hint for the minutes and the translation. Never applied to the captions. */
export interface Misheard {
  heard: string;
  name: string;
}

export interface Dictionary {
  id: string;
  name: string;
  languageCode: string;
  initialPrompt?: string | null;
  hotwords: string[];
  /** Read-only hints from older files (misheard form → correct spelling); carried through on save. */
  misheard?: Misheard[];
  isBuiltIn: boolean;
  createdAt?: string;
  updatedAt?: string;
}

/** A provider profile (`settings.json` → `ApiProviders`). Base URL and key are DPAPI secrets. */
export interface ApiProvider {
  Id: string;
  /** bailian | openai | azure | custom */
  Preset: string;
  Name: string;
  Region: string;
  WorkspaceId: string;
  AuthMode: string;
  HeaderName: string;
  Proxy: string;
  ApiVersion: string;
  TimeoutSeconds: number;
  MaxRetries: number;
  ExactChatUrl: boolean;
}

export interface FeatureSettings {
  /** Empty = the primary provider. */
  ProviderId: string;
  Model: string;
  /** ASR / TTS protocol id; empty = the provider preset's default. */
  Protocol: string;
  Voice: string;
  MaxConcurrency: number;
}

export type FeatureKey = "asr" | "translation" | "summary" | "tts" | "speech-translation";
export const FEATURES: FeatureKey[] = ["asr", "translation", "summary", "tts", "speech-translation"];

export interface ApiFeatures {
  Asr: FeatureSettings;
  Translation: FeatureSettings;
  Summary: FeatureSettings;
  Tts: FeatureSettings;
  SpeechTranslation: FeatureSettings;
}

export const FEATURE_FIELD: Record<FeatureKey, keyof ApiFeatures> = {
  asr: "Asr",
  translation: "Translation",
  summary: "Summary",
  tts: "Tts",
  "speech-translation": "SpeechTranslation",
};

/** Segmented ASR protocols: one request per VAD segment, usable for captions and files. */
export const ASR_PROTOCOLS = ["chat-audio", "qwen-asr", "openai-transcriptions", "azure-fast-transcription", "azure-short-audio"];
export const TTS_PROTOCOLS = ["openai-speech", "dashscope-tts", "azure-tts"];
export const VOICE_PROTOCOLS = ["qwen-livetranslate", "pipeline", "azure-speech-translation"];
/** ASR / TTS protocols whose endpoint takes no model name. */
export const NO_MODEL_PROTOCOLS: string[] = ["azure-fast-transcription", "azure-short-audio", "azure-tts"];
/** Streaming ASR protocols (realtime captions only; files fall back to the preset's segmented one). */
export const STREAMING_ASR_PROTOCOLS = ["qwen-asr-realtime"];
export const isStreamingAsr = (p: string) => STREAMING_ASR_PROTOCOLS.indexOf(p) >= 0;
/** ASR protocols that cannot pass the dictionary to the recognizer. */
export const NO_HINT_PROTOCOLS: string[] = ["azure-short-audio", "qwen-asr-realtime"];
/** Only an Azure Speech provider speaks these (and it speaks no others). */
export const isAzureProtocol = (p: string) => p.startsWith("azure-");

export interface FeaturePresetView {
  protocol: string;
  model: string;
  models: string[];
  voice: string;
  voices: string[];
}

export interface PresetView {
  id: string;
  name: string;
  regions: { id: string; baseUrl: string }[];
  /** The region is typed in and the base URL is optional (Azure Speech). */
  freeRegion: boolean;
  asr: FeaturePresetView | null;
  /** Streaming recognition for captions, when the provider offers it. */
  asrStreaming: FeaturePresetView | null;
  translation: FeaturePresetView | null;
  summary: FeaturePresetView | null;
  tts: FeaturePresetView | null;
  speechTranslation: FeaturePresetView | null;
  docs: string[];
}

export interface ProviderView {
  provider: ApiProvider;
  baseUrl: string;
  hasKey: boolean;
}

export interface ApiConfigView {
  providers: ProviderView[];
  primaryProviderId: string;
  features: ApiFeatures;
  status: { feature: FeatureKey; providerId: string; ready: boolean }[];
  presets: PresetView[];
}

export interface FeatureTestResult {
  message: string;
  /** TTS: base64 audio. */
  audio: string | null;
  mime: string | null;
}

/** minutes.json (kiku_ai::minutes). Speakers appear as `{S1}` tokens. */
export interface MinutesFishbone {
  head: string;
  bones: { category: string; items: string[] }[];
}

export interface MinutesTopic {
  start: number;
  startLine: number;
  title: string;
  summary: string;
  points: string[];
  pointTimes: number[];
  pointLines: number[];
  fishbone?: MinutesFishbone | null;
  closed: boolean;
}

export interface MinutesPoint {
  text: string;
  line: number;
  time: number;
}

export interface MinutesQa {
  question: string;
  answer: string;
  asker: string;
  line: number;
  time: number;
}

export interface Minutes {
  title: string;
  summary: string;
  points: MinutesPoint[];
  steps?: MinutesPoint[];
  qa?: MinutesQa[];
  topics: MinutesTopic[];
  conclusions: string[];
  todos: { task: string; owner: string; due?: string | null }[];
  terms: { name: string; note: string; heard: string[] }[];
  covered: number;
  final: boolean;
  meetingType: string;
  language: string;
  model: string;
  updatedAt: string;
}

export interface MinutesStatus {
  /** idle | generating | error | consent | unavailable */
  state: string;
  error: string;
}

export interface SearchHit {
  sessionId: string;
  startedAt: string;
  meetingTitle: string;
  kind: string;
  section: string;
  sourceId: string;
  startMs: number;
  speaker: string | null;
  speakerName: string | null;
  before: string;
  matched: string;
  after: string;
}

export interface SearchPage {
  hits: SearchHit[];
  hasMore: boolean;
  liveSessionId: string | null;
}

export interface MinutesView {
  minutes: Minutes | null;
  names: Record<string, string>;
  status: MinutesStatus;
  mdPath: string;
  mdExists: boolean;
  live: boolean;
  rolling: boolean;
  apiReady: boolean;
  hasRecording: boolean;
  captionCount: number;
  /** `single` (lecture) or `group`, from meeting-meta.json. */
  meetingType?: string;
}

export interface WavStatus {
  capturing: boolean;
  path: string | null;
  seconds: number;
  elapsedMs: number;
  error: string;
}

export interface StartOptions {
  recognitionLanguage?: string;
  /** Local caption language (`ja` / `en` / `zh`). */
  localRecognitionLanguage?: string;
  translationEnabled?: boolean;
  captureType?: string;
  captureTarget?: string | null;
  recordSystemAudio?: boolean;
  recordMicrophone?: boolean;
  microphoneDeviceId?: string | null;
  /** `single` | `group` (used by the minutes). */
  meetingType?: string;
  /** 会前资料: the ticked terms of this meeting (temporary; never saved to the settings). */
  materials?: MaterialInput[];
}

/** 会前资料: one term of the start dialog's checklist. */
export interface MaterialInput {
  name: string;
  /** Forms a recognizer is likely to produce instead of `name`. Hints for the minutes and the translation only. */
  heard: string[];
  /** 「同时存入词典」: also add it to the active user dictionary. */
  saveToDictionary: boolean;
}

/** The text of one dropped file, read locally. */
export interface MaterialText {
  text: string;
  chars: number;
  truncated: boolean;
}

/** One term the model found in the materials. */
export interface ExtractedTerm {
  name: string;
  note?: string;
  heard: string[];
}

/** What happens to one candidate term when merged into the active dictionary. */
export type MaterialTermState = "present" | "duplicate" | "accepted" | "overLimit" | "invalid";

/** The active dictionary with the meeting's terms layered after it. */
export interface MaterialMergePlan {
  hotwords: string[];
  /** One entry per candidate, in input order. */
  states: MaterialTermState[];
  /** The accepted terms with their heard hints. */
  temp: { name: string; heard: string[] }[];
  /** Free term slots after the merge. */
  remaining: number;
  /** How many candidates do not take effect. */
  overLimit: number;
}

export const api = {
  bootstrap: () => invoke<Bootstrap>("bootstrap"),
  settings: () => invoke<Settings>("get_settings"),
  saveSettings: (settings: Settings) => invoke<void>("save_settings", { settings }),

  start: (options: StartOptions) => invoke<PreflightReport>("meeting_start", { options }),
  stop: () => invoke<void>("meeting_stop"),
  preflight: () => invoke<PreflightReport>("preflight"),
  setLiveTranslation: (enabled: boolean) => invoke<void>("set_live_translation", { enabled }),
  recentMeetings: (limit = 30) => invoke<Meeting[]>("recent_meetings", { limit }),
  meetingDetail: (sessionId: string) => invoke<{ meeting: Meeting; segments: Segment[] }>("meeting_detail", { sessionId }),
  searchMeetings: (query: string, offset = 0) => invoke<SearchPage>("search_meetings", { query, offset }),
  deleteMeeting: (sessionId: string) => invoke<void>("delete_meeting", { sessionId }),
  openPath: (path: string, select = false) => invoke<void>("open_path", { path, select }),
  speakerNames: (sessionId: string) => invoke<Record<string, string>>("get_speaker_names", { sessionId }),
  setSpeakerNames: (sessionId: string, names: Record<string, string>) =>
    invoke<Record<string, string>>("set_speaker_names", { sessionId, names }),
  setSegmentSpeaker: (sessionId: string, segmentId: string, speaker: string) =>
    invoke<void>("set_segment_speaker", { sessionId, segmentId, speaker }),
  deleteSegment: (sessionId: string, segmentId: string) => invoke<void>("delete_segment", { sessionId, segmentId }),
  voiceprints: () => invoke<VoiceprintInfo[]>("list_voiceprints"),
  renameVoiceprint: (from: string, to: string) => invoke<VoiceprintInfo[]>("rename_voiceprint", { from, to }),
  deleteVoiceprint: (name: string) => invoke<VoiceprintInfo[]>("delete_voiceprint", { name }),
  deleteAllVoiceprints: () => invoke<void>("delete_all_voiceprints"),

  showOverlay: () => invoke<void>("show_overlay"),
  hideOverlay: () => invoke<void>("hide_overlay"),
  overlayVisible: () => invoke<boolean>("overlay_visible"),
  setClickThrough: (enabled: boolean) => invoke<void>("set_click_through", { enabled }),
  openPlayback: (sessionId: string, startMs: number | null = null) => invoke<void>("open_playback", { sessionId, startMs }),

  minutes: (sessionId: string) => invoke<MinutesView>("minutes_get", { sessionId }),
  minutesGenerate: (sessionId: string, reset: boolean) => invoke<void>("minutes_generate", { sessionId, reset }),
  /** Saves the meeting form and regenerates. `meetingType` is `single` or `group`. */
  minutesSetType: (sessionId: string, meetingType: string) =>
    invoke<void>("minutes_set_type", { sessionId, meetingType }),
  /** Adds a glossary term to the active dictionary; returns the dictionary name. */
  minutesAddTerm: (sessionId: string, name: string) => invoke<string>("minutes_add_term", { sessionId, name }),

  /** 会前资料: reads one .txt / .md / .docx / .pptx locally. */
  materialsReadFile: (path: string) => invoke<MaterialText>("materials_read_file", { path }),
  /** Sends the text to the meeting-summary API and returns the terms it found. */
  materialsExtractTerms: (text: string) => invoke<ExtractedTerm[]>("materials_extract_terms", { text }),
  /** How the ticked terms merge into the active dictionary (limits, duplicates, capacity). */
  materialsPreview: (items: MaterialInput[]) => invoke<MaterialMergePlan>("materials_preview", { items }),
  /** Manual entry: one term per line, same formats as the dictionary paste. */
  materialsParseLines: (text: string) => invoke<MaterialInput[]>("materials_parse_lines", { text }),
  /** The native file picker; returns the chosen paths. */
  materialsPickFiles: () => invoke<string[]>("materials_pick_files"),
  wavStart: () => invoke<WavStatus>("wav_capture_start"),
  wavStatus: () => invoke<WavStatus>("wav_capture_status"),
  wavStop: () => invoke<WavStatus>("wav_capture_stop"),
  recognizeWav: (path: string, language: string) =>
    invoke<Array<{ startMs: number; endMs: number; text: string }>>("recognize_wav", { path, language }),

  environment: () => invoke<{ checks: DependencyCheck[]; overall: string }>("environment"),
  modelStatus: () => invoke<ModelStatus[]>("model_status"),
  downloadModel: (which: string) => invoke<void>("download_model", { which }),
  cancelDownload: () => invoke<void>("cancel_download"),

  capturePreviews: () => invoke<CapturePreview[]>("capture_previews"),
  devices: () => invoke<Devices>("audio_devices"),
  meterStart: (deviceId: string | null) => invoke<boolean>("meter_start", { deviceId }),
  meterLevel: () => invoke<number>("meter_level"),
  meterStop: () => invoke<void>("meter_stop"),

  dictionaries: (language: string) => invoke<Dictionary[]>("list_dictionaries", { language }),
  activeDictionary: (language: string) => invoke<Dictionary>("active_dictionary", { language }),
  saveDictionary: (profile: Dictionary) => invoke<Dictionary>("save_dictionary", { profile }),
  activateDictionary: (language: string, id: string) => invoke<void>("activate_dictionary", { language, id }),
  deleteDictionary: (id: string) => invoke<void>("delete_dictionary", { id }),
  restoreDictionaries: () => invoke<void>("restore_dictionaries"),

  apiConfig: () => invoke<ApiConfigView>("api_config"),
  /** `key`: null keeps the stored key. */
  saveApiProvider: (provider: ApiProvider, baseUrl: string, key: string | null) =>
    invoke<ApiProvider>("save_api_provider", { provider, baseUrl, key }),
  deleteApiProvider: (id: string) => invoke<void>("delete_api_provider", { id }),
  clearApiProviderKey: (id: string) => invoke<void>("clear_api_provider_key", { id }),
  saveApiFeatures: (primaryProviderId: string, features: ApiFeatures) =>
    invoke<void>("save_api_features", { primaryProviderId, features }),
  testApiProvider: (id: string) => invoke<string>("test_api_provider", { id }),
  testApiFeature: (feature: FeatureKey) => invoke<FeatureTestResult>("test_api_feature", { feature }),

  voiceSetupStatus: () => invoke<VoiceSetupStatus>("voice_setup_status"),
  voiceInstallVbcable: () => invoke<void>("voice_install_vbcable"),
  voiceSetInstalled: (installed: boolean) => invoke<void>("voice_set_installed", { installed }),
  renderDevices: () => invoke<RenderDevice[]>("render_devices"),
  /** Push-to-talk session (kiku-app voice.rs). `voice_test` plays on the monitor device / default speakers only. */
  voiceEnable: () => invoke<VoiceStatus>("voice_enable"),
  voiceDisable: () => invoke<VoiceStatus>("voice_disable"),
  voiceReload: () => invoke<VoiceStatus>("voice_reload"),
  voiceStatus: () => invoke<VoiceStatus>("voice_status"),
  voiceTest: (text?: string | null) => invoke<void>("voice_test", { text: text ?? null }),
};

/** A caption line reassigned (`speaker`) or deleted by hand. */
export interface SegmentChange {
  sessionId: string;
  segmentId: string;
  speaker: string | null;
  deleted: boolean;
}

export interface Events {
  caption: Caption;
  translation: TranslationEvent;
  session: string;
  meeting: Meeting;
  "meeting-deleted": string;
  "speaker-names-changed": string;
  "segment-changed": SegmentChange;
  "session-fault": string;
  preflight: PreflightReport;
  "settings-changed": Settings;
  "overlay-visible": boolean;
  "model-progress": { which: string; progress: InstallProgress };
  minutes: { sessionId: string; status: MinutesStatus };
  "minutes-privacy": string;
  "playback-open": string | { sessionId: string; startMs: number | null };
  voice: VoiceStatus;
}

/** Subscribes to an app event; returns a function that unsubscribes (safe to call before the
 *  subscription resolves). */
export function on<K extends keyof Events>(name: K, handler: (payload: Events[K]) => void): () => void {
  let stop: UnlistenFn | null = null;
  let cancelled = false;
  listen<Events[K]>(name, (e) => handler(e.payload)).then((fn) => {
    if (cancelled) fn();
    else stop = fn;
  });
  return () => {
    cancelled = true;
    stop?.();
  };
}

/** Error text from a rejected invoke (commands reject with a string). */
export function errorText(e: unknown): string {
  return typeof e === "string" ? e : e instanceof Error ? e.message : JSON.stringify(e);
}

/** Maps a queue job state to what the timeline shows. */
export function translationState(jobState: string): TranslationState {
  switch (jobState) {
    case "Succeeded":
      return "translated";
    case "FailedPermanent":
      return "failed";
    case "Pending":
    case "InProgress":
    case "RetryScheduled":
      return "translating";
    default:
      return "none";
  }
}

export function clock(ms: number): string {
  const total = Math.max(0, Math.floor(ms / 1000));
  const h = Math.floor(total / 3600);
  const m = Math.floor((total % 3600) / 60);
  const s = total % 60;
  const two = (n: number) => String(n).padStart(2, "0");
  return h > 0 ? `${h}:${two(m)}:${two(s)}` : `${two(m)}:${two(s)}`;
}

export function dateTime(iso: string | null | undefined): string {
  if (!iso) return "—";
  const d = new Date(iso);
  return Number.isNaN(d.getTime()) ? iso : d.toLocaleString();
}

export function bytes(n: number): string {
  if (!n) return "0 MB";
  return n >= 1024 ** 3 ? `${(n / 1024 ** 3).toFixed(2)} GB` : `${(n / 1024 ** 2).toFixed(0)} MB`;
}
