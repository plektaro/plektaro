<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
<script lang="ts">
  import { api } from "../lib/api";
  import type { components } from "../lib/api-types";
  import LabelChip from "./LabelChip.svelte";

  let { owner, name, chosen = $bindable() }: { owner: string; name: string; chosen: string[] } = $props();

  let labels = $state<components["schemas"]["LabelView"][]>([]);

  // svelte-ignore state_referenced_locally
  api
    .GET("/api/v1/repos/{owner}/{name}/labels", { params: { path: { owner, name } } })
    .then(({ data }) => (labels = data ?? []));
</script>

{#if labels.length > 0}
  <fieldset class="row">
    <legend>Labels</legend>
    {#each labels as label (label.name)}
      <label title={label.description}
        ><input type="checkbox" value={label.name} bind:group={chosen} />
        <LabelChip name={label.name} color={label.color} /></label
      >
    {/each}
  </fieldset>
{/if}
