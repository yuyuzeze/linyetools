<script lang="ts">
  // Meeting playback: the recording with its captions; the current line follows the video.
  import { onMount, tick } from "svelte";
  import { convertFileSrc } from "@tauri-apps/api/core";
  import { api, clock, dateTime, errorText, on, type Meeting, type Segment } from "../api";
  import SpeakerBadge from "../components/SpeakerBadge.svelte";
  import { langName, setLang, t } from "../i18n.svelte";
  import { speakerName } from "../speaker";

  let { initialSession, initialStartMs = null }: { initialSession: string | null; initialStartMs?: number | null } = $props();

  let meeting = $state<Meeting | null>(null);
  let segments = $state<Segment[]>([]);
  let speakerNames = $state<Record<string, string>>({});
  let error = $state("");
  let loading = $state(false);

  let video = $state<HTMLVideoElement | null>(null);
  let currentMs = $state(0);
  let rate = $state(1);
  /** Shifts captions against the video, in ms (positive = captions later). */
  let offsetMs = $state(0);
  let query = $state("");
  let follow = $state(true);
  let list = $state<HTMLElement | null>(null);
  /** A start time asked for by the minutes' ▶ link, applied once the video can seek. */
  let pendingSeekMs = $state<number | null>(null);

  const source = $derived(meeting?.hasRecording && meeting.recordingPath ? convertFileSrc(meeting.recordingPath) : null);
  const filtered = $derived.by(() => {
    const q = query.trim().toLowerCase();
    return q
      ? segments.filter((s) => {
          const name = speakerName(s.speaker, speakerNames) ?? "";
          return s.text.toLowerCase().includes(q) || (s.translation ?? "").toLowerCase().includes(q) || name.toLowerCase().includes(q);
        })
      : segments;
  });
  const currentId = $derived.by(() => {
    const at = currentMs - offsetMs;
    let hit: string | null = null;
    for (const s of segments) {
      if (s.startMs > at) break;
      hit = s.id;
    }
    return hit;
  });

  async function load(id: string, startMs: number | null = null) {
    if (meeting?.id === id && startMs != null) {
      pendingSeekMs = startMs;
      applySeek();
      return;
    }
    pendingSeekMs = startMs;
    loading = true;
    error = "";
    try {
      const detail = await api.meetingDetail(id);
      meeting = detail.meeting;
      segments = detail.segments;
      speakerNames = await api.speakerNames(id).catch(() => ({}));
      currentMs = 0;
      document.title = `KikuCaption · ${dateTime(detail.meeting.startedAt)}`;
    } catch (e) {
      error = errorText(e);
    } finally {
      loading = false;
    }
  }

  onMount(() => {
    api.settings().then((s) => setLang(s.UiLanguage)).catch(() => {});
    if (initialSession) load(initialSession, initialStartMs);
    const stops = [
      on("playback-open", (p) => (typeof p === "string" ? load(p) : load(p.sessionId, p.startMs ?? null))),
      on("settings-changed", (s) => setLang(s.UiLanguage)),
      on("meeting-deleted", (id) => {
        if (meeting?.id === id) {
          meeting = null;
          segments = [];
          speakerNames = {};
        }
      }),
      on("segment-changed", (c) => {
        if (meeting?.id !== c.sessionId) return;
        if (c.deleted) segments = segments.filter((x) => x.id !== c.segmentId);
        else {
          const seg = segments.find((x) => x.id === c.segmentId);
          if (seg) seg.speaker = c.speaker;
        }
      }),
      on("speaker-names-changed", (id) => {
        if (meeting?.id !== id) return;
        api.speakerNames(id).then((names) => {
          if (meeting?.id === id) speakerNames = names;
        }).catch(() => {});
      }),
    ];
    return () => stops.forEach((stop) => stop());
  });

  $effect(() => {
    if (video) video.playbackRate = rate;
  });

  // Keeps the current line in view while playing.
  $effect(() => {
    const id = currentId;
    if (!follow || !id || !list) return;
    tick().then(() => list?.querySelector(`[data-id="${id}"]`)?.scrollIntoView({ block: "nearest", behavior: "smooth" }));
  });

  function seek(s: Segment) {
    if (!video) return;
    video.currentTime = Math.max(0, (s.startMs + offsetMs) / 1000);
    video.play().catch(() => {});
  }

  function applySeek() {
    if (pendingSeekMs == null || !video || video.readyState < 1) return;
    video.currentTime = Math.max(0, (pendingSeekMs + offsetMs) / 1000);
    pendingSeekMs = null;
    video.play().catch(() => {});
  }

  function nudge(deltaMs: number) {
    offsetMs = Math.round((offsetMs + deltaMs) / 100) * 100;
  }
</script>

<main class="playback">
  {#if error}
    <p class="notice bad">{error}</p>
  {:else if loading && !meeting}
    <p class="muted center">{t("Common.Loading")}</p>
  {:else if !meeting}
    <p class="muted center">{t("Playback.NoCaptions")}</p>
  {:else}
    <section class="player">
      <header class="meta">
        <strong>{dateTime(meeting.startedAt)}</strong>
        <span class="chip">{langName(meeting.language)}</span>
        <span class="muted small">{meeting.segmentCount} · {meeting.directory}</span>
        <span class="spacer"></span>
        <button class="ghost" onclick={() => api.openPath(meeting!.directory)}>{t("Home.OpenFolder")}</button>
      </header>
      {#if source}
        <!-- svelte-ignore a11y_media_has_caption -->
        <video bind:this={video} src={source} controls onloadedmetadata={applySeek} ontimeupdate={() => (currentMs = (video?.currentTime ?? 0) * 1000)}></video>
      {:else}
        <div class="novideo muted">{t("Playback.NoRecording")}</div>
      {/if}
      <div class="controls row">
        <label class="field inline">
          <span>{t("Playback.Speed")}</span>
          <select bind:value={rate}>
            {#each [0.5, 0.75, 1, 1.25, 1.5, 2] as r}<option value={r}>{r}×</option>{/each}
          </select>
        </label>
        <span class="small">{t("Playback.Offset", (offsetMs / 1000).toFixed(1))}</span>
        <button onclick={() => nudge(-500)}>−0.5s</button>
        <button onclick={() => nudge(500)}>+0.5s</button>
        <button class="ghost" disabled={offsetMs === 0} onclick={() => (offsetMs = 0)}>0</button>
        <span class="spacer"></span>
        <label class="check"><input type="checkbox" bind:checked={follow} /> {t("Playback.Follow")}</label>
      </div>
    </section>
    <section class="captions card">
      <input class="search" type="search" bind:value={query} placeholder={t("Playback.Search")} />
      <div class="list" bind:this={list}>
        {#each filtered as s (s.id)}
          <button class="seg" class:current={s.id === currentId} data-id={s.id} onclick={() => seek(s)} disabled={!source}>
            <span class="time">{clock(s.startMs)}</span>
            <span class="body">
              <span><SpeakerBadge speaker={s.speaker} name={speakerName(s.speaker, speakerNames)} />{s.text}</span>
              {#if s.translation}<span class="tr">{s.translation}</span>{/if}
            </span>
          </button>
        {:else}
          <p class="muted center">{t("Playback.NoCaptions")}</p>
        {/each}
      </div>
    </section>
  {/if}
</main>

<style>
  .playback {
    height: 100vh;
    display: grid;
    grid-template-columns: minmax(0, 1fr) minmax(320px, 420px);
    gap: 12px;
    padding: 12px;
    box-sizing: border-box;
  }
  .player {
    display: flex;
    flex-direction: column;
    gap: 8px;
    min-height: 0;
  }
  .meta {
    display: flex;
    align-items: center;
    gap: 8px;
    min-width: 0;
  }
  .meta .small {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  video,
  .novideo {
    flex: 1;
    min-height: 0;
    width: 100%;
    background: #111;
    border-radius: 10px;
  }
  .novideo {
    display: grid;
    place-items: center;
  }
  .inline {
    display: flex;
    flex-direction: row;
    align-items: center;
    gap: 6px;
  }
  .captions {
    display: flex;
    flex-direction: column;
    min-height: 0;
    padding: 10px;
    gap: 8px;
  }
  .search {
    width: 100%;
    box-sizing: border-box;
  }
  .list {
    flex: 1;
    overflow: auto;
    display: flex;
    flex-direction: column;
    gap: 2px;
  }
  .seg {
    display: flex;
    gap: 10px;
    text-align: left;
    border: 0;
    border-radius: 8px;
    background: transparent;
    padding: 6px 8px;
    font: inherit;
    color: inherit;
  }
  .seg:hover:not(:disabled) {
    border: 0;
    background: var(--surface-2);
  }
  .seg:disabled {
    opacity: 1;
    cursor: default;
  }
  .seg.current {
    background: color-mix(in srgb, var(--accent) 16%, transparent);
  }
  .time {
    color: var(--muted);
    font-variant-numeric: tabular-nums;
    font-size: 12px;
    padding-top: 2px;
  }
  .body {
    display: flex;
    flex-direction: column;
    gap: 2px;
  }
  .tr {
    color: var(--accent);
    font-size: 0.92em;
  }
  .center {
    text-align: center;
    margin: 40px 0;
  }
  .bad {
    grid-column: 1 / -1;
  }
</style>
