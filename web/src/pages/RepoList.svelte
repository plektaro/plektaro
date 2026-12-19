<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
<script lang="ts">
  import type { components } from "../lib/api-types";
  import { href } from "../lib/router.svelte";

  let { repos, owner = false }: { repos: components["schemas"]["RepoView"][]; owner?: boolean } = $props();
</script>

<ul class="list">
  {#each repos as repo (repo.path)}
    <li>
      <a href={href([repo.owner, repo.name])}>{owner ? repo.name : `${repo.owner}/${repo.name}`}</a>
      {#if repo.private}<span class="badge">private</span>{/if}
    </li>
  {/each}
</ul>
