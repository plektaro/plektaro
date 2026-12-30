<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
<!-- What the log of the repository's work does not account for (RFC 0003): nothing is shown if there is nothing. -->
<script lang="ts">
  import { api } from "../lib/api";
  import type { components } from "../lib/api-types";

  type Unconfirmed = components["schemas"]["UnconfirmedView"];

  let { owner, name }: { owner: string; name: string } = $props();

  let standing = $state<components["schemas"]["StandingView"] | null>(null);

  const open = $derived(standing?.unconfirmed ?? []);
  const adopted = $derived(open.filter((ref) => !ref.recorded));
  const astray = $derived(open.filter((ref) => ref.recorded));
  /** The baselines that wait, each once, with the refs it names. */
  const waiting = $derived(
    [...new Set(open.flatMap((ref) => ref.baseline ?? []))].map((id) => ({
      id,
      refs: open.filter((ref) => ref.baseline === id),
    })),
  );
  const unsigned = $derived(open.filter((ref) => !ref.baseline));

  /** A few names, and how many more there are. */
  function names(refs: Unconfirmed[]) {
    const shown = refs.slice(0, 5).map((ref) => ref.ref.replace(/^refs\/(heads|tags)\//, ""));
    return shown.join(", ") + (refs.length > shown.length ? ` and ${refs.length - shown.length} more` : "");
  }

  async function load() {
    const params = { path: { owner, name } };
    standing = (await api.GET("/api/v1/repos/{owner}/{name}/work/standing", { params })).data ?? null;
  }

  load();
</script>

{#if standing?.sha1}
  <section class="panel stack" aria-label="Rules">
    <p><strong>The rules of this repository cannot be checked.</strong> It uses SHA-1, and they need SHA-256: <code>plektaro convert</code> on the server converts it.</p>
  </section>
{:else if open.length > 0}
  <section class="panel stack" aria-label="Rules">
    {#if astray.length > 0}
      <p>
        <strong class="error">Not where the log leads: {names(astray)}.</strong>
        Moved past the log or against the rules. Find out what happened before you confirm it.
      </p>
    {/if}
    {#if adopted.length > 0}
      <p>
        <strong>Not confirmed yet: {names(adopted)}.</strong>
        This was here before the rules, so it counts as invalid until a baseline says that the rules begin here.
      </p>
    {/if}
    <p class="muted">Deployments of these are refused until then. In a clone:</p>
    {#each waiting as { id, refs } (id)}
      <p class="muted">{names(refs)}: {refs[0]?.agreed} of {refs[0]?.threshold} persons agree. Another one:</p>
      <pre>plk adopt --approve {id}</pre>
    {/each}
    {#if unsigned.length > 0}
      <p class="muted">{names(unsigned)}: nobody has signed yet.</p>
      <pre>plk adopt</pre>
    {/if}
  </section>
{/if}
