<script lang="ts">
  // One-time notice before rolling minutes first send meeting text to the cloud API. The backend
  // waits (status `consent`) until it is acknowledged; the choice is saved in settings.
  import { onMount } from "svelte";
  import { on } from "../api";
  import { t } from "../i18n.svelte";
  import { app } from "../store.svelte";
  import Modal from "./Modal.svelte";

  let open = $state(false);

  onMount(() => {
    const stops = [
      on("minutes-privacy", () => {
        if (!app.settings?.MinutesPrivacyAck) open = true;
      }),
      on("minutes", (e) => {
        if (e.status.state === "consent" && !app.settings?.MinutesPrivacyAck) open = true;
      }),
    ];
    return () => stops.forEach((s) => s());
  });

  async function answer(keepRolling: boolean) {
    open = false;
    await app.update({ MinutesPrivacyAck: true, MinutesRolling: keepRolling }).catch(app.fail.bind(app));
  }
</script>

{#if open}
  <Modal title={t("Minutes.PrivacyTitle")} width={480} onclose={() => answer(true)}>
    <p>{t("Minutes.PrivacyBody")}</p>
    <p class="small muted">{t("Minutes.PrivacyLocalToo")}</p>
    {#snippet actions()}
      <button onclick={() => answer(false)}>{t("Minutes.PrivacyTurnOff")}</button>
      <button class="primary" onclick={() => answer(true)}>{t("Minutes.PrivacyOk")}</button>
    {/snippet}
  </Modal>
{/if}
