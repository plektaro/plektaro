<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
<script lang="ts">
  let { name, color = "888888", title = "" }: { name: string; color?: string; title?: string } = $props();
</script>

<span class="badge label" style:--label={`#${color}`} {title}>{name}</span>
