<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
<!-- What someone wrote, as it is, with links for `#12` and for whole ids of commits. OPEN: Markdown. -->
<script lang="ts">
  import { short } from "../lib/format";
  import { href } from "../lib/router.svelte";

  let { owner, name, text }: { owner: string; name: string; text: string } = $props();

  /** Text and, at every odd place, `#` and the number of an issue or a pull request, or the id of a commit. */
  const parts = $derived(text.split(/(?<![\w&/#])(#\d{1,9}|[0-9a-f]{64}|[0-9a-f]{40})\b/));
</script>

<p class="said">
  {#each parts as part, i}{#if i % 2 && part.startsWith("#")}<a href={href([owner, name, "issues", part.slice(1)])}>{part}</a>{:else if i % 2}<a class="mono" href={href([owner, name, "commit", part])}>{short(part)}</a>{:else}{part}{/if}{/each}
</p>
