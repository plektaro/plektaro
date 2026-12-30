<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
<!-- The releases of a repository; at `/releases/tag/<tag>` one of them. -->
<script lang="ts">
  import { api } from "../lib/api";
  import type { components } from "../lib/api-types";
  import { ago, short, size, when } from "../lib/format";
  import { go, href, route } from "../lib/router.svelte";
  import Text from "./Text.svelte";

  type Release = components["schemas"]["ReleaseView"];

  let {
    owner,
    name,
    tag = null,
    mayWrite,
    mayRemove,
  }: { owner: string; name: string; tag?: string | null; mayWrite: boolean; mayRemove: boolean } = $props();

  const PAGE = 30;
  let releases = $state<Release[] | null>(null);
  let error = $state("");
  /** The release that is about to be removed: asked once more. */
  let removing = $state("");
  const skip = $derived(Number(route.query.get("skip")) || 0);

  async function load(tag: string | null, skip: number) {
    const path = { owner, name };
    if (tag) {
      const { data, error: problem } = await api.GET("/api/v1/repos/{owner}/{name}/releases/{tag}", {
        params: { path: { ...path, tag } },
      });
      releases = data ? [data] : [];
      error = problem?.error ?? "";
    } else {
      const { data, error: problem } = await api.GET("/api/v1/repos/{owner}/{name}/releases", {
        params: { path, query: { skip } },
      });
      releases = data ?? [];
      error = problem?.error ?? "";
    }
  }

  async function publish(tag: string) {
    const { data, error: problem } = await api.PATCH("/api/v1/repos/{owner}/{name}/releases/{tag}", {
      params: { path: { owner, name, tag } },
      body: { publish: true },
    });
    error = problem?.error ?? "";
    if (data) releases = releases?.map((r) => (r.tag === tag ? data : r)) ?? null;
  }

  async function remove(tag: string) {
    removing = "";
    const { error: problem } = await api.DELETE("/api/v1/repos/{owner}/{name}/releases/{tag}", {
      params: { path: { owner, name, tag } },
    });
    if (problem) error = problem.error;
    else {
      releases = releases?.filter((r) => r.tag !== tag) ?? null;
      go(href([owner, name, "releases"]));
    }
  }

  function file(release: Release, name_: string) {
    const parts = ["api", "v1", "repos", owner, name, "releases", release.tag, "files", name_];
    return href(parts);
  }

  /** The repository's files at the release: by the tag's name, unless that names something else by now. */
  function source({ tag, commit, tag_commit }: Release) {
    const at = tag_commit === commit ? `refs/tags/${tag}` : commit;
    return href([owner, name, "archive", ...`${at}.tar.gz`.split("/")]);
  }

  $effect(() => {
    load(tag, skip);
  });
</script>

{#if !tag}
  <div class="row">
    <h2>Releases</h2>
    <span class="grow"></span>
    {#if mayWrite}<a class="button" href={href([owner, name, "releases", "new"])}>New release</a>{/if}
  </div>
{/if}
{#if error}<p class="error">{error}</p>{/if}

{#each releases ?? [] as release (release.tag)}
  <section class="panel">
    <div class="row">
      <h3><a href={href([owner, name, "releases", "tag", release.tag])}>{release.title}</a></h3>
      {#if !release.published}<span class="badge">draft</span>{/if}
      {#if release.prerelease}<span class="badge">prerelease</span>{/if}
      <span class="grow"></span>
      {#if mayWrite && !release.published}<button onclick={() => publish(release.tag)}>Publish</button>{/if}
      {#if release.published ? mayRemove : mayWrite}
        {#if removing === release.tag}
          <span>Its files are gone then.</span>
          <button onclick={() => remove(release.tag)}>Remove it</button>
          <button onclick={() => (removing = "")}>Keep it</button>
        {:else}
          <button onclick={() => (removing = release.tag)}>Remove</button>
        {/if}
      {/if}
    </div>
    <p class="muted">
      {release.tag} at
      <a class="mono" href={href([owner, name, "commit", release.commit])}>{short(release.commit)}</a>
      · {release.author ?? "someone"},
      <span title={when(release.published ?? release.created)}>{ago(release.published ?? release.created)}</span>
    </p>
    {#if !release.tag_commit}
      <p class="error">The tag is gone.</p>
    {:else if release.tag_commit !== release.commit}
      <p class="error">
        The tag names another commit by now: <span class="mono">{short(release.tag_commit)}</span>.
      </p>
    {/if}
    {#if release.notes}<Text {owner} {name} text={release.notes} />{/if}
    <table class="files">
      <tbody>
        {#each release.files as f (f.name)}
          <tr>
            <td><a href={file(release, f.name)} download>{f.name}</a></td>
            <td class="muted">{size(f.size)}</td>
            <td class="mono muted" title={`SHA-256 ${f.sha256}`}>{short(f.sha256)}…</td>
          </tr>
        {/each}
        {#if release.tag_commit}
          <tr>
            <td>
              <a href={source(release)} download>The repository's files</a>
            </td>
            <td class="muted">.tar.gz</td>
            <td></td>
          </tr>
        {/if}
      </tbody>
    </table>
  </section>
{:else}
  {#if releases && !error}<p class="panel muted">No releases{skip ? " further back" : " yet"}.</p>{/if}
{/each}

{#if !tag && releases}
  <p class="row">
    {#if skip > 0}
      <a href={href([owner, name, "releases"], { skip: skip > PAGE ? skip - PAGE : null })}>Newer</a>
    {/if}
    {#if releases.length === PAGE}<a href={href([owner, name, "releases"], { skip: skip + PAGE })}>Older</a>{/if}
  </p>
{/if}
