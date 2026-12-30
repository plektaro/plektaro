<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
<script lang="ts">
  import { api } from "../lib/api";
  import type { components } from "../lib/api-types";
  import { ago, short, size, when } from "../lib/format";
  import { href } from "../lib/router.svelte";

  type Content = components["schemas"]["ContentView"];
  type CommitView = components["schemas"]["CommitView"];

  let {
    owner,
    name,
    ref,
    path,
    linkRef,
  }: { owner: string; name: string; ref: string; path: string; linkRef: string | null } = $props();

  let content = $state<Content | null>(null);
  let latest = $state<CommitView | null>(null);
  let readme = $state<string | null>(null);
  let error = $state("");
  /** The line the address points at (`#L12`); its row is marked once the file is shown. */
  let hash = $state(location.hash);

  const crumbs = $derived(path ? path.split("/") : []);
  const raw = $derived(
    `/api/v1/repos/${encodeURIComponent(owner)}/${encodeURIComponent(name)}/raw?` +
      new URLSearchParams({ ref, path }).toString(),
  );

  const archive = $derived(href([owner, name, "archive", ...`${ref}.tar.gz`.split("/")]));

  function at(parts: string[]) {
    return href([owner, name, "src", ...parts], { ref: linkRef });
  }

  async function load(ref: string, path: string) {
    const repo = { owner, name };
    content = null;
    readme = null;
    const answer = await api.GET("/api/v1/repos/{owner}/{name}/contents", {
      params: { path: repo, query: { ref, path } },
    });
    content = answer.data ?? null;
    error = answer.error?.error ?? "";
    const history = await api.GET("/api/v1/repos/{owner}/{name}/commits", {
      params: { path: repo, query: { ref, path, limit: 1 } },
    });
    latest = history.data?.[0] ?? null;
    if (content?.type === "tree") {
      const file = content.entries.find((e) => e.kind !== "tree" && /^readme(\.(md|markdown|txt))?$/i.test(e.name));
      if (file) {
        const answer = await api.GET("/api/v1/repos/{owner}/{name}/contents", {
          params: { path: repo, query: { ref, path: path ? `${path}/${file.name}` : file.name } },
        });
        readme = answer.data?.type === "file" ? (answer.data.text ?? null) : null;
      }
    }
  }

  $effect(() => {
    load(ref, path);
  });

  $effect(() => {
    const update = () => (hash = location.hash);
    addEventListener("hashchange", update);
    return () => removeEventListener("hashchange", update);
  });

  /** Scrolls the marked line into view when it is shown – it was not there when the page loaded. */
  function marked(row: HTMLElement) {
    if (`#${row.id}` === location.hash) row.scrollIntoView({ block: "center" });
  }
</script>

<nav class="crumbs">
  <a href={at([])}>{name}</a>
  {#each crumbs as crumb, index (index)}
    / <a href={at(crumbs.slice(0, index + 1))}>{crumb}</a>
  {/each}
</nav>

{#if latest}
  <div class="panel latest">
    <a href={href([owner, name, "commit", latest.id])}>{latest.summary}</a>
    <span class="muted">{latest.author.name}</span>
    <span class="grow"></span>
    <a class="mono" href={href([owner, name, "commit", latest.id])}>{short(latest.id)}</a>
    <span class="muted" title={when(latest.committer.time)}>{ago(latest.committer.time)}</span>
    <a href={href([owner, name, "commits"], { ref: linkRef, path: path || null })}>History</a>
    {#if !path}<a href={archive} download title={`The files at ${ref}, as .tar.gz`}>Download</a>{/if}
  </div>
{/if}

{#if error}
  <p class="error">{error}</p>
{:else if content === null}
  <p class="muted">Loading…</p>
{:else if content.type === "tree"}
  <table class="files">
    <tbody>
      {#if path}
        <tr><td colspan="2"><a href={at(crumbs.slice(0, -1))}>..</a></td></tr>
      {/if}
      {#each content.entries as entry (entry.name)}
        <tr>
          <td>
            <span class="kind" aria-hidden="true">{entry.kind === "tree" ? "▸" : entry.kind === "submodule" ? "⇢" : "·"}</span>
            {#if entry.kind === "submodule"}
              <span title={`submodule at ${entry.id}`}>{entry.name} @ {short(entry.id)}</span>
            {:else}
              <a href={at([...crumbs, entry.name])}>{entry.name}{entry.kind === "tree" ? "/" : ""}</a>
            {/if}
          </td>
          <td class="muted right">{entry.size !== null && entry.size !== undefined ? size(entry.size) : ""}</td>
        </tr>
      {/each}
    </tbody>
  </table>
  {#if readme !== null}
    <section class="panel readme"><pre>{readme}</pre></section>
  {/if}
{:else}
  <div class="filebar">
    <span class="muted">{size(content.size)}</span>
    <span class="grow"></span>
    <a href={raw} download>Download</a>
  </div>
  {#if content.lfs}
    <p class="panel">
      Kept with Git LFS: {size(content.lfs.size)}, SHA-256 <span class="mono">{short(content.lfs.oid)}</span>. Clone the
      repository with Git LFS to get it.
    </p>
  {:else if content.text !== null && content.text !== undefined}
    <table class="code">
      <tbody>
        {#each content.text.replace(/\n$/, "").split("\n") as line, index (index)}
          <tr id={`L${index + 1}`} class:marked={hash === `#L${index + 1}`} {@attach marked}>
            <td class="number"><a href={`#L${index + 1}`}>{index + 1}</a></td>
            <td><pre>{line}</pre></td>
          </tr>
        {/each}
      </tbody>
    </table>
  {:else}
    <p class="panel muted">{content.binary ? "A binary file." : "Too large to show."} Download it to see it.</p>
  {/if}
{/if}
