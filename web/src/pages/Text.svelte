<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
<!-- What someone wrote, as it is, with links for `#12`. OPEN: Markdown. -->
<script lang="ts">
  import { href } from "../lib/router.svelte";

  let { owner, name, text }: { owner: string; name: string; text: string } = $props();

  /** Text and, at every odd place, the number of an issue or a pull request. */
  const parts = $derived(text.split(/(?<![\w&/#])#(\d{1,9})\b/));
</script>

<p class="said">
  {#each parts as part, i}{#if i % 2}<a href={href([owner, name, "issues", part])}>#{part}</a>{:else}{part}{/if}{/each}
</p>
