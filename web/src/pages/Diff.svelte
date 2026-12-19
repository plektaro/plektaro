<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
<script lang="ts">
  import type { components } from "../lib/api-types";
  import { ago } from "../lib/format";

  type DiffView = components["schemas"]["DiffView"];
  type FileDiff = components["schemas"]["FileDiffView"];
  type LineView = components["schemas"]["LineView"];
  type CommentView = components["schemas"]["CommentView"];
  type Side = components["schemas"]["SideView"];

  let {
    diff,
    comments = [],
    commit = null,
    oncomment = null,
  }: {
    diff: DiffView;
    /** Comments on lines; those on `commit` are shown at their line. */
    comments?: CommentView[];
    commit?: string | null;
    /** Comments on a line, if the viewer may. */
    oncomment?: ((path: string, line: number, side: Side, body: string) => Promise<boolean>) | null;
  } = $props();

  /** The line a comment is being written for: `path|side|line`. */
  let writing = $state<string | null>(null);
  let text = $state("");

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

  /** Where a line is: the new side unless it was deleted. */
  function place(file: FileDiff, line: LineView): { path: string; side: Side; number: number } | null {
    if (line.kind === "deleted" && file.old_path && line.old) return { path: file.old_path, side: "old", number: line.old };
    if (file.new_path && line.new) return { path: file.new_path, side: "new", number: line.new };
    return null;
  }

  function key(at: { path: string; side: Side; number: number }) {
    return `${at.path}|${at.side}|${at.number}`;
  }

  function at(file: FileDiff, line: LineView) {
    const where = place(file, line);
    if (!where) return [];
    return comments.filter(
      (c) => c.commit === commit && c.path === where.path && c.side === where.side && c.line === where.number,
    );
  }

  async function send(file: FileDiff, line: LineView) {
    const where = place(file, line);
    if (!where || !oncomment || !text.trim()) return;
    if (await oncomment(where.path, where.number, where.side, text)) {
      text = "";
      writing = null;
    }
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
              {@const where = place(file, line)}
              {@const here = at(file, line)}
              <tr class={line.kind}>
                <td class="number">{line.old ?? ""}</td>
                <td class="number">
                  {#if oncomment && where}
                    <button class="add" title="Comment on this line" onclick={() => (writing = key(where))}>+</button>
                  {/if}
                  {line.new ?? ""}
                </td>
                <td><pre>{marks[line.kind]}{line.text}</pre></td>
              </tr>
              {#if here.length > 0 || (where && writing === key(where))}
                <tr class="notes">
                  <td colspan="3">
                    {#each here as note (note.id)}
                      <div class="note">
                        <strong>{note.author ?? "someone"}</strong>
                        <span class="muted">{ago(note.created)}</span>
                        <p>{note.body}</p>
                      </div>
                    {/each}
                    {#if where && writing === key(where)}
                      <form
                        class="note"
                        onsubmit={(event) => {
                          event.preventDefault();
                          send(file, line);
                        }}
                      >
                        <textarea bind:value={text} rows="3" aria-label="Comment"></textarea>
                        <div class="row">
                          <button type="submit">Comment</button>
                          <button type="button" onclick={() => (writing = null)}>Cancel</button>
                        </div>
                      </form>
                    {/if}
                  </td>
                </tr>
              {/if}
            {/each}
          {/each}
        </tbody>
      </table>
    {/if}
  </section>
{/each}
{#if diff.truncated}
  <p class="panel muted">The rest is too large to show here – fetch it and look at it with Git.</p>
{/if}
