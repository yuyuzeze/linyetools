<script lang="ts">
  // 纪要 view of the main card: rolling meeting minutes (minutes.json), live while a meeting runs.
  import { onMount } from "svelte";
  import { api, clock, errorText, on, type Meeting, type MinutesTopic, type MinutesView } from "../api";
  import { t } from "../i18n.svelte";
  import { app, timeline } from "../store.svelte";
  import Modal from "./Modal.svelte";

  let { meeting }: { meeting: Meeting } = $props();

  let view = $state<MinutesView | null>(null);
  let loadError = $state("");
  let starting = $state(false);
  let added = $state<Record<string, boolean>>({});

  const m = $derived(view?.minutes ?? null);
  const status = $derived(view?.status.state ?? "idle");
  const busy = $derived(starting || status === "generating");
  const lecture = $derived(m?.meetingType === "single");
  const steps = $derived(m?.steps ?? []);
  const questions = $derived(m?.qa ?? []);
  const kind = $derived(view?.meetingType === "single" ? "single" : "group");

  async function load() {
    const id = meeting.id;
    try {
      const v = await api.minutes(id);
      if (meeting.id === id) view = v;
      loadError = "";
    } catch (e) {
      loadError = errorText(e);
    }
  }

  // Reload when the shown meeting changes (and when it stops being live).
  $effect(() => {
    meeting.id;
    meeting.isLive;
    added = {};
    load();
  });

  onMount(() => {
    const stops = [
      on("minutes", (e) => {
        if (e.sessionId !== meeting.id) return;
        if (view) view.status = e.status;
        load();
      }),
      on("speaker-names-changed", (id) => {
        if (id === meeting.id) load();
      }),
    ];
    return () => stops.forEach((s) => s());
  });

  /** `{S1}` → the name from speakers.json, else the label. */
  function names(text: string | null | undefined): string {
    if (!text) return "";
    const map = view?.names ?? {};
    return text.replace(/\{\s*(S\d{1,3})\s*\}/g, (_, label: string) => map[label] || label);
  }

  /** 生成纪要 / 重新生成 of a finished meeting: asks the meeting form first. */
  let picking = $state(false);
  let picked = $state<"group" | "single">("group");

  function pickType() {
    picked = kind;
    picking = true;
  }

  /** Saves the chosen form and generates from scratch. */
  async function generateAs(next: "group" | "single") {
    picking = false;
    if (!view || view.live || busy) return;
    starting = true;
    try {
      await api.minutesSetType(meeting.id, next);
    } catch (e) {
      const text = errorText(e);
      if (!text.startsWith("NoApi")) app.notify(`${t("Minutes.Error.Failed")} ${text}`, "bad");
    } finally {
      starting = false;
      load();
    }
  }

  async function generate(reset: boolean) {
    starting = true;
    try {
      await api.minutesGenerate(meeting.id, reset);
    } catch (e) {
      const text = errorText(e);
      if (!text.startsWith("NoApi")) app.notify(`${t("Minutes.Error.Failed")} ${text}`, "bad");
    } finally {
      starting = false;
      load();
    }
  }

  /** 加入词典: only the spelling goes into the dictionary; the heard forms are not entries. */
  async function addTerm(name: string) {
    try {
      const dict = await api.minutesAddTerm(meeting.id, name);
      added[name] = true;
      app.notify(t("Minutes.TermAdded", name, dict));
      load();
    } catch (e) {
      app.notify(`${t("Minutes.TermAddFailed")} ${errorText(e)}`, "bad");
    }
  }

  /** A topic's start time, or null when it is unknown (old minutes.json without a start line). */
  function topicTime(topic: MinutesTopic): number | null {
    return topic.start > 0 || topic.startLine > 0 ? topic.start : null;
  }

  /** A point's time, or null when no caption line could be attributed to it (shown without a link, not as 00:00). */
  function pointTime(topic: MinutesTopic, j: number): number | null {
    const ms = topic.pointTimes[j] ?? 0;
    return ms > 0 ? ms : null;
  }

  function play(ms: number) {
    api.openPlayback(meeting.id, ms).catch(app.fail.bind(app));
  }

  function errorMessage(raw: string): string {
    return raw.startsWith("NoApi") ? t("Minutes.Error.NoApi") : `${t("Minutes.Error.Failed")} ${raw}`;
  }

  function updated(iso: string): string {
    const d = new Date(iso);
    return isNaN(d.getTime()) ? "" : d.toLocaleTimeString();
  }
</script>

<div class="minutes">
  <div class="bar row">
    {#if status === "generating" || starting}
      <span class="chip live">{t("Minutes.Status.Generating")}</span>
    {:else if status === "error"}
      <span class="chip warn" title={view?.status.error}>{errorMessage(view?.status.error ?? "")}</span>
    {:else if status === "consent"}
      <span class="chip warn">{t("Minutes.Status.Consent")}</span>
    {:else if status === "unavailable" || (view && !view.apiReady)}
      <span class="chip warn">{t("Minutes.Error.NoApi")}</span>
    {:else if view?.rolling}
      <span class="chip ok">{t("Minutes.Status.Rolling")}</span>
    {/if}
    {#if m?.final}<span class="chip ok">{t("Minutes.Final")}</span>{/if}
    {#if m?.updatedAt}<span class="small muted">{t("Minutes.UpdatedAt", updated(m.updatedAt))}</span>{/if}
    <span class="spacer"></span>
    {#if view}
      {#if view.live}
        <button disabled={busy || !view.apiReady || view.captionCount === 0} onclick={() => generate(false)}>{t("Minutes.UpdateNow")}</button>
      {:else if m && !m.final}
        <button class="primary" disabled={busy || !view.apiReady} onclick={() => generate(false)}>{t("Minutes.Continue")}</button>
        <button disabled={busy || !view.apiReady} onclick={pickType}>{t("Minutes.Regenerate")}</button>
      {:else}
        <button class={m ? "" : "primary"} disabled={busy || !view.apiReady || view.captionCount === 0} onclick={pickType}>
          {m ? t("Minutes.Regenerate") : t("Minutes.Generate")}
        </button>
      {/if}
      {#if view.mdExists}
        <button onclick={() => api.openPath(view!.mdPath).catch(app.fail.bind(app))}>{t("Minutes.OpenMd")}</button>
      {/if}
    {/if}
  </div>

  <div class="scroller">
    {#if loadError}
      <p class="notice bad small">{loadError}</p>
    {/if}
    {#if !m || m.points.length + m.topics.length + m.summary.length + steps.length + questions.length === 0}
      <div class="empty">
        <h3>{t("Minutes.EmptyTitle")}</h3>
        <p class="muted small">{view?.live ? (view.rolling ? t("Minutes.EmptyLive") : t("Minutes.EmptyLiveOff")) : t("Minutes.EmptyHint")}</p>
        <p class="faint small">{t("Minutes.PrivacyNote")}</p>
      </div>
    {:else}
      <header>
        <h2>{names(m.title) || t("Minutes.Untitled")}</h2>
        {#if m.summary}<p class="summary">{names(m.summary)}</p>{/if}
      </header>

      {#if m.points.length > 0 || m.topics.length > 0 || !lecture}
      <section>
        {#if m.topics.length === 0 && m.points.length > 0}
          <h3>{lecture ? t("Minutes.Knowledge") : t("Minutes.Points")}</h3>
          <ul>
            {#each m.points as point, i (i)}
              <li>
                {names(point.text)}
                {#if point.time > 0}
                  <button class="link mono small" title={t("Minutes.JumpCaption")} onclick={() => timeline.jump(point.time)}>{clock(point.time)}</button>
                  {#if view?.hasRecording}<button class="link small" title={t("Minutes.JumpPlayback")} onclick={() => play(point.time)}>▶</button>{/if}
                {/if}
              </li>
            {/each}
          </ul>
        {:else if m.topics.length > 0 || !lecture}
        <h3>{lecture ? t("Minutes.Chapters") : t("Minutes.Topics")}</h3>
        {#each m.topics as topic, i (i)}
          {@const start = topicTime(topic)}
          <article class="topic" class:open={!topic.closed}>
            <div class="row head">
              {#if start !== null}
                <button class="link mono" title={t("Minutes.JumpCaption")} onclick={() => timeline.jump(start)}>{clock(start)}</button>
                {#if view?.hasRecording}<button class="link" title={t("Minutes.JumpPlayback")} onclick={() => play(start)}>▶</button>{/if}
              {/if}
              <strong>{i + 1}. {names(topic.title)}</strong>
              {#if !topic.closed}<span class="chip live">{t("Minutes.Ongoing")}</span>{/if}
            </div>
            {#if topic.summary}<p class="muted">{names(topic.summary)}</p>{/if}
            {#if topic.points.length}
              <ul>
                {#each topic.points as point, j (j)}
                  {@const ms = pointTime(topic, j)}
                  <li>
                    {names(point)}
                    {#if ms !== null}
                      <button class="link mono small" title={t("Minutes.JumpCaption")} onclick={() => timeline.jump(ms)}>{clock(ms)}</button>
                      {#if view?.hasRecording}<button class="link small" title={t("Minutes.JumpPlayback")} onclick={() => play(ms)}>▶</button>{/if}
                    {/if}
                  </li>
                {/each}
              </ul>
            {/if}
            {#if topic.fishbone && topic.fishbone.bones.length}
              <div class="fishbone" title={t("Minutes.Fishbone")}>
                <div class="bones">
                  {#each topic.fishbone.bones as bone, k (k)}
                    <div class="bone">
                      <span class="cat">{names(bone.category)}</span>
                      {#each bone.items as item}<span class="item">{names(item)}</span>{/each}
                    </div>
                  {/each}
                </div>
                <div class="spine"></div>
                <div class="fishhead">{names(topic.fishbone.head) || t("Minutes.Fishbone")}</div>
              </div>
            {/if}
          </article>
        {/each}
        {/if}
      </section>
      {/if}

      {#if lecture && steps.length}
        <section>
          <h3>{t("Minutes.Steps")}</h3>
          <ol>
            {#each steps as step, i (i)}
              <li>
                {names(step.text)}
                {#if step.time > 0}
                  <button class="link mono small" title={t("Minutes.JumpCaption")} onclick={() => timeline.jump(step.time)}>{clock(step.time)}</button>
                  {#if view?.hasRecording}<button class="link small" title={t("Minutes.JumpPlayback")} onclick={() => play(step.time)}>▶</button>{/if}
                {/if}
              </li>
            {/each}
          </ol>
        </section>
      {/if}

      {#if lecture && questions.length}
        <section>
          <h3>{t("Minutes.Qa")}</h3>
          <ul class="qa">
            {#each questions as item, i (i)}
              <li>
                <div>
                  {names(item.question)}
                  {#if item.asker}<span class="chip">{names(item.asker)}</span>{/if}
                  {#if item.time > 0}
                    <button class="link mono small" title={t("Minutes.JumpCaption")} onclick={() => timeline.jump(item.time)}>{clock(item.time)}</button>
                    {#if view?.hasRecording}<button class="link small" title={t("Minutes.JumpPlayback")} onclick={() => play(item.time)}>▶</button>{/if}
                  {/if}
                </div>
                {#if item.answer}<p class="muted">{names(item.answer)}</p>{/if}
              </li>
            {/each}
          </ul>
        </section>
      {/if}

      {#if !lecture && m.conclusions.length}
        <section>
          <h3>{t("Minutes.Conclusions")}</h3>
          <ul>{#each m.conclusions as c}<li>{names(c)}</li>{/each}</ul>
        </section>
      {/if}

      {#if !lecture && m.todos.length}
        <section>
          <h3>{t("Minutes.Todos")}</h3>
          <ul class="todos">
            {#each m.todos as todo}
              <li>
                ☐ {names(todo.task)}
                <span class="chip">{names(todo.owner) || t("Minutes.NoOwner")}</span>
                {#if todo.due}<span class="small muted">{t("Minutes.Due")} {names(todo.due)}</span>{/if}
              </li>
            {/each}
          </ul>
        </section>
      {/if}

      {#if m.terms.length}
        <section>
          <h3>{lecture ? t("Minutes.TermsConcepts") : t("Minutes.Terms")}</h3>
          <p class="small faint">{t("Minutes.TermsHint")}</p>
          <ul class="terms">
            {#each m.terms as term (term.name)}
              <li class="row">
                <span><strong>{term.name}</strong>{#if term.note} — {names(term.note)}{/if}
                  {#if term.heard.length}<span class="small muted">（{t("Minutes.Heard")} {term.heard.join("、")}）</span>{/if}</span>
                <span class="spacer"></span>
                <button class="small" disabled={added[term.name]} onclick={() => addTerm(term.name)}>
                  {added[term.name] ? t("Minutes.TermAddedShort") : t("Minutes.AddToDictionary")}
                </button>
              </li>
            {/each}
          </ul>
        </section>
      {/if}
    {/if}
  </div>
</div>

{#if picking}
  <Modal title={t("Minutes.PickTypeTitle")} width={420} onclose={() => (picking = false)}>
    <div class="types">
      <label class="check"><input type="radio" bind:group={picked} value="group" /> {t("Summary.Group")}</label>
      <label class="check"><input type="radio" bind:group={picked} value="single" /> {t("Summary.Single")}</label>
    </div>
    {#if m}<p class="small muted">{t("Minutes.PickTypeReplace")}</p>{/if}
    {#snippet actions()}
      <button onclick={() => (picking = false)}>{t("Common.Cancel")}</button>
      <button class="primary" onclick={() => generateAs(picked)}>{m ? t("Minutes.Regenerate") : t("Minutes.Generate")}</button>
    {/snippet}
  </Modal>
{/if}

<style>
  .minutes {
    min-height: 0;
    display: grid;
    grid-template-rows: auto 1fr;
  }
  .bar {
    padding: 6px 12px;
    border-bottom: 1px solid var(--line);
    flex-wrap: wrap;
  }
  .types {
    display: flex;
    gap: 18px;
  }
  .scroller {
    overflow: auto;
    padding: 10px 16px 18px;
    display: grid;
    gap: 14px;
    align-content: start;
  }
  .empty {
    display: grid;
    gap: 6px;
    place-content: center;
    text-align: center;
    min-height: 220px;
  }
  h2 {
    margin: 0 0 4px;
  }
  h3 {
    margin: 0 0 6px;
    font-size: 14px;
    color: var(--muted);
  }
  .summary {
    line-height: 1.6;
  }
  .topic {
    padding: 8px 10px;
    border-radius: 8px;
    border-left: 3px solid var(--line);
    margin-bottom: 8px;
  }
  .topic.open {
    border-left-color: var(--accent);
    background: var(--accent-soft);
  }
  .head {
    gap: 6px;
  }
  ul {
    margin: 4px 0 0;
    padding-left: 20px;
    line-height: 1.6;
  }
  .todos,
  .terms {
    list-style: none;
    padding-left: 0;
  }
  .terms li {
    padding: 3px 0;
    border-bottom: 1px dashed var(--line);
  }
  .link {
    border: 0;
    background: transparent;
    padding: 0 3px;
    color: var(--accent);
    cursor: pointer;
  }
  .link:hover {
    text-decoration: underline;
    background: transparent;
  }
  .fishbone {
    margin-top: 8px;
    display: grid;
    grid-template-columns: 1fr auto;
    grid-template-rows: auto auto;
    align-items: center;
    gap: 0 8px;
  }
  .bones {
    grid-column: 1;
    display: flex;
    flex-wrap: wrap;
    gap: 6px;
  }
  .bone {
    display: grid;
    gap: 2px;
    align-content: start;
    min-width: 110px;
    padding: 6px 8px;
    border: 1px solid var(--line);
    border-top: 3px solid var(--accent);
    border-radius: 6px;
    background: var(--surface);
    transform: skewX(-8deg);
  }
  .bone > * {
    transform: skewX(8deg);
  }
  .cat {
    font-weight: 600;
    font-size: 13px;
  }
  .item {
    font-size: 12px;
    color: var(--muted);
  }
  .spine {
    grid-column: 1;
    grid-row: 2;
    height: 3px;
    margin-top: 6px;
    background: var(--accent);
    border-radius: 2px;
  }
  .fishhead {
    grid-column: 2;
    grid-row: 1 / span 2;
    padding: 8px 12px;
    border-radius: 6px 24px 24px 6px;
    background: var(--accent);
    color: #fff;
    font-weight: 600;
    max-width: 200px;
  }
</style>
