<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
<!-- Which job of another repository says what a job runs. -->
<script lang="ts">
  import type { components } from "../lib/api-types";
  import { short } from "../lib/format";
  import { href } from "../lib/router.svelte";

  let { shared }: { shared: components["schemas"]["SharedView"] } = $props();

  const file = $derived(
    `${href([...shared.repository.split("/"), "src", ".plektaro", "shared.toml"])}?ref=${encodeURIComponent(shared.commit)}`,
  );
</script>

<span class="muted">
  runs <a href={file} title={shared.commit}>{shared.job} of {shared.repository} at <span class="mono">{short(shared.commit)}</span></a>
</span>
