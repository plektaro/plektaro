<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
<script lang="ts">
  import { api, CSRF } from "../lib/api";
  import type { components } from "../lib/api-types";
  import { size } from "../lib/format";
  import { go, href } from "../lib/router.svelte";

  let { owner, name, refs }: { owner: string; name: string; refs: components["schemas"]["RefsView"] } = $props();

  /** The most the browser hashes at once: it has no way to do it in parts. */
  const MOST = 1 << 30;

  // svelte-ignore state_referenced_locally
  let tag = $state(refs.tags.at(-1)?.name ?? "");
  let title = $state("");
  let notes = $state("");
  let prerelease = $state(false);
  let files = $state<File[]>([]);
  let busy = $state("");
  let error = $state("");

  const tooLarge = $derived(files.find((f) => f.size > MOST));

  /** Sends one file with its SHA-256, by which the server knows that it has it whole. */
  async function send(file: File) {
    const hash = new Uint8Array(await crypto.subtle.digest("SHA-256", await file.arrayBuffer()));
    const sha256 = Array.from(hash, (b) => b.toString(16).padStart(2, "0")).join("");
    const path = href(["api", "v1", "repos", owner, name, "releases", tag, "files", file.name], { sha256 });
    const headers = { ...CSRF, "content-type": "application/octet-stream" };
    const answer = await fetch(path, { method: "PUT", headers, body: file });
    if (!answer.ok) throw new Error((await answer.json().catch(() => null))?.error ?? `${file.name}: ${answer.status}`);
  }

  async function create(publish: boolean) {
    error = "";
    const at = { params: { path: { owner, name, tag } } };
    busy = "Making a draft…";
    const made = await api.POST("/api/v1/repos/{owner}/{name}/releases", {
      params: { path: { owner, name } },
      body: { tag, title, notes, prerelease },
    });
    if (made.error) {
      error = made.error.error;
      busy = "";
      return;
    }
    try {
      for (const file of files) {
        busy = `Sending ${file.name} (${size(file.size)})…`;
        await send(file);
      }
      if (publish) {
        const { error: problem } = await api.PATCH("/api/v1/repos/{owner}/{name}/releases/{tag}", {
          ...at,
          body: { publish: true },
        });
        if (problem) throw new Error(problem.error);
      }
      go(href([owner, name, "releases", "tag", tag]));
    } catch (problem) {
      // Nothing half done stays. If it was published after all, those who only write cannot remove it.
      const { data } = await api.GET("/api/v1/repos/{owner}/{name}/releases/{tag}", at);
      if (data && !data.published) await api.DELETE("/api/v1/repos/{owner}/{name}/releases/{tag}", at);
      error = problem instanceof Error ? problem.message : String(problem);
    }
    busy = "";
  }
</script>

<h2>New release</h2>
{#if refs.tags.length === 0}
  <div class="panel">
    <p>A release is of a tag. Push one:</p>
    <pre>git tag v0.1.0
git push origin v0.1.0</pre>
  </div>
{:else}
  <form
    class="stack"
    onsubmit={(event) => {
      event.preventDefault();
      create(true);
    }}
  >
    <label>
      Tag
      <select bind:value={tag} disabled={!!busy}>
        {#each refs.tags as t (t.name)}<option value={t.name}>{t.name}</option>{/each}
      </select>
    </label>
    <input bind:value={title} aria-label="Title" placeholder={tag} maxlength="256" disabled={!!busy} />
    <textarea bind:value={notes} rows="8" aria-label="Notes" placeholder="What is new, and what to do" disabled={!!busy}
    ></textarea>
    <label>
      Files
      <input
        type="file"
        multiple
        disabled={!!busy}
        onchange={(event) => (files = Array.from(event.currentTarget.files ?? []))}
      />
    </label>
    <label><input type="checkbox" bind:checked={prerelease} disabled={!!busy} /> Not meant for everyone yet</label>
    {#if tooLarge}
      <p class="error">{tooLarge.name} is too large for the browser. In a clone: plk release create {tag} --file …</p>
    {/if}
    <p class="muted">Once it is published, its files never change.</p>
    <div class="row">
      <button type="submit" disabled={!!busy || !!tooLarge}>Publish</button>
      <button type="button" disabled={!!busy || !!tooLarge} onclick={() => create(false)}>Keep as a draft</button>
      <span class="muted" role="status">{busy}</span>
    </div>
    {#if error}<p class="error">{error}</p>{/if}
  </form>
{/if}
