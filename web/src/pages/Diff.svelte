<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
<script lang="ts">
  import type { components } from "../lib/api-types";

  type DiffView = components["schemas"]["DiffView"];
  type FileDiff = components["schemas"]["FileDiffView"];

  let { diff }: { diff: DiffView } = $props();

  function counts(file: FileDiff) {
    let added = 0;
    let deleted = 0;
    for (const hunk of file.hunks)
      for (const line of hunk.lines) {
        if (line.kind === "added") added += 1;
        if (line.kind === "deleted") deleted += 1;
      }
    return { added, deleted };
  }

  function title(file: FileDiff) {
    if (file.change === "renamed" || file.change === "copied") return `${file.old_path} → ${file.new_path}`;
    return file.new_path ?? file.old_path ?? "";
  }

  const totals = $derived(
    diff.files.map(counts).reduce((a, b) => ({ added: a.added + b.added, deleted: a.deleted + b.deleted }), {
      added: 0,
      deleted: 0,
    }),
  );
  const marks = { context: " ", added: "+", deleted: "-" } as const;
</script>

<p class="muted">
  {diff.files.length} {diff.files.length === 1 ? "file" : "files"} changed,
  <span class="added">+{totals.added}</span> <span class="deleted">−{totals.deleted}</span>
</p>

{#each diff.files as file, index (index)}
  {@const count = counts(file)}
  <section class="diff">
    <header>
      <span class="badge">{file.change.replace("_", " ")}</span>
      <span class="mono">{title(file)}</span>
      <span class="grow"></span>
      <span class="added">+{count.added}</span> <span class="deleted">−{count.deleted}</span>
    </header>
    {#if file.binary}
      <p class="muted pad">A binary file.</p>
    {:else if file.hunks.length === 0}
      <p class="muted pad">{file.change === "renamed" ? "Moved without changes." : "Only its mode changed."}</p>
    {:else}
      <table class="code">
        <tbody>
          {#each file.hunks as hunk, h (h)}
            <tr class="hunk"><td class="number"></td><td class="number"></td><td><pre>{hunk.header}</pre></td></tr>
            {#each hunk.lines as line, l (l)}
              <tr class={line.kind}>
                <td class="number">{line.old ?? ""}</td>
                <td class="number">{line.new ?? ""}</td>
                <td><pre>{marks[line.kind]}{line.text}</pre></td>
              </tr>
            {/each}
          {/each}
        </tbody>
      </table>
    {/if}
  </section>
{/each}
{#if diff.truncated}
  <p class="panel muted">The rest is too large to show here – fetch the commit and look at it with Git.</p>
{/if}
