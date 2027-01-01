<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
<script lang="ts">
  import { api } from "../lib/api";
  import type { components } from "../lib/api-types";
  import { fromGitHub } from "../lib/github";
  import { go, href, route } from "../lib/router.svelte";
  import { mayChange, session } from "../lib/session.svelte";
  import Code from "./Code.svelte";
  import Commit from "./Commit.svelte";
  import Commits from "./Commits.svelte";
  import Compare from "./Compare.svelte";
  import Deployments from "./Deployments.svelte";
  import Issue from "./Issue.svelte";
  import Issues from "./Issues.svelte";
  import Labels from "./Labels.svelte";
  import NewIssue from "./NewIssue.svelte";
  import NewRelease from "./NewRelease.svelte";
  import Pull from "./Pull.svelte";
  import Pulls from "./Pulls.svelte";
  import Releases from "./Releases.svelte";
  import Run from "./Run.svelte";
  import Runs from "./Runs.svelte";
  import Settings from "./Settings.svelte";
  import Standing from "./Standing.svelte";

  type Repo = components["schemas"]["RepoView"];
  type Refs = components["schemas"]["RefsView"];

  let { owner, name, rest }: { owner: string; name: string; rest: string[] } = $props();

  let repo = $state<Repo | null>(null);
  let refs = $state<Refs | null>(null);
  let missing = $state("");

  const tab = $derived(rest[0] ?? "src");
  /** The branch, tag or commit the address names; the default branch otherwise. */
  const ref = $derived(route.query.get("ref") ?? refs?.default ?? null);
  const path = $derived(tab === "src" ? rest.slice(1).join("/") : (route.query.get("path") ?? ""));
  const clone = $derived(repo ? `${location.origin}${repo.path}` : "");
  /** Whether the caller may open pull requests, ask for deployments and start jobs: write on the repository. */
  const mayOpen = $derived(mayChange() && (repo?.permission === "write" || repo?.permission === "admin"));
  /** The `ref` to put into links: only when it is not the default branch. */
  const linkRef = $derived(route.query.get("ref"));

  async function load() {
    const params = { params: { path: { owner, name } } };
    const { data, error } = await api.GET("/api/v1/repos/{owner}/{name}", params);
    repo = data ?? null;
    missing = error?.error ?? "";
    if (repo) refs = (await api.GET("/api/v1/repos/{owner}/{name}/refs", params)).data ?? null;
  }

  function choose(event: Event) {
    const value = (event.currentTarget as HTMLSelectElement).value;
    const query = Object.fromEntries(route.query);
    go(href([owner, name, ...rest], { ...query, ref: value === refs?.default ? null : value, page: null }));
  }

  function copy() {
    navigator.clipboard?.writeText(clone);
  }

  // An address as GitHub has it leads to the same thing here; the line it points at stays.
  $effect(() => {
    if (!refs) return;
    const there = fromGitHub(rest, [...refs.branches, ...refs.tags].map((r) => r.name), refs.default ?? "");
    if (there) go(href([owner, name, ...there.parts], there.query) + location.hash, true);
  });

  load();
</script>

{#if missing}
  <h1>{owner}/{name}</h1>
  <p class="error">{missing}</p>
{:else if repo}
  <div class="title">
    <h1><a href={href([owner])}>{owner}</a> / <a href={href([owner, name])}>{name}</a></h1>
    {#if repo.private}<span class="badge">private</span>{/if}
    <span class="grow"></span>
    <input class="clone" readonly value={clone} aria-label="Address to clone" onfocus={(e) => e.currentTarget.select()} />
    <button onclick={copy}>Copy</button>
  </div>

  <nav class="tabs">
    <a href={href([owner, name], { ref: linkRef })} class:active={tab === "src"}>Code</a>
    <a href={href([owner, name, "commits"], { ref: linkRef })} class:active={tab === "commits" || tab === "commit"}
      >Commits</a
    >
    <a href={href([owner, name, "pulls"])} class:active={tab === "pulls" || tab === "pull" || tab === "compare"}
      >Pull requests</a
    >
    <a href={href([owner, name, "issues"])} class:active={tab === "issues"}>Issues</a>
    <a href={href([owner, name, "runs"])} class:active={tab === "runs"}>Jobs</a>
    <a href={href([owner, name, "deployments"])} class:active={tab === "deployments"}>Deployments</a>
    <a href={href([owner, name, "releases"])} class:active={tab === "releases"}>Releases</a>
    {#if repo.permission === "admin"}
      <a href={href([owner, name, "settings"])} class:active={tab === "settings"}>Settings</a>
    {/if}
    <span class="grow"></span>
    {#if refs && (tab === "src" || tab === "commits") && refs.branches.length + refs.tags.length > 0}
      <select value={ref} onchange={choose} aria-label="Branch or tag">
        {#if ref && !refs.branches.some((b) => b.name === ref) && !refs.tags.some((t) => t.name === ref)}
          <option value={ref}>{ref.slice(0, 10)}</option>
        {/if}
        <optgroup label="Branches">
          {#each refs.branches as branch (branch.name)}<option value={branch.name}>{branch.name}</option>{/each}
        </optgroup>
        {#if refs.tags.length > 0}
          <optgroup label="Tags">
            {#each refs.tags as tag (tag.name)}<option value={tag.name}>{tag.name}</option>{/each}
          </optgroup>
        {/if}
      </select>
    {/if}
  </nav>

  <!-- Where it matters: what the rules protect, and what may be deployed. -->
  <div hidden={!(tab === "src" && !path) && !["pulls", "pull", "deployments", "settings"].includes(tab)}>
    <Standing {owner} {name} />
  </div>

  {#if refs && refs.branches.length === 0 && tab !== "settings" && tab !== "issues"}
    <div class="panel">
      <p>This repository is empty. Push to it:</p>
      <pre>git remote add origin {clone}
git push -u origin main</pre>
    </div>
  {:else if tab === "src" && ref}
    <Code {owner} {name} {ref} {path} {linkRef} />
  {:else if tab === "commits" && ref}
    <Commits {owner} {name} {ref} {path} {linkRef} />
  {:else if tab === "commit" && rest[1]}
    {#key rest[1]}<Commit {owner} {name} id={rest[1]} />{/key}
  {:else if tab === "issues" && rest[1] === "new"}
    <NewIssue {owner} {name} mayLabel={mayOpen} />
  {:else if tab === "issues" && rest[1] === "labels"}
    <Labels {owner} {name} mayEdit={mayOpen} />
  {:else if tab === "issues" && rest[1] && /^\d+$/.test(rest[1])}
    {#key rest[1]}<Issue {owner} {name} number={Number(rest[1])} />{/key}
  {:else if tab === "issues"}
    <Issues {owner} {name} />
  {:else if tab === "pulls"}
    <Pulls {owner} {name} {mayOpen} />
  {:else if tab === "pull" && rest[1] && /^\d+$/.test(rest[1])}
    {#key rest[1]}<Pull {owner} {name} number={Number(rest[1])} />{/key}
  {:else if tab === "compare" && refs}
    <Compare {owner} {name} {refs} {mayOpen} />
  {:else if tab === "runs" && rest[1] && /^\d+$/.test(rest[1])}
    {#key rest[1]}<Run {owner} {name} number={Number(rest[1])} mayStart={mayOpen} />{/key}
  {:else if tab === "runs"}
    <Runs {owner} {name} mayStart={mayOpen} />
  {:else if tab === "deployments" && refs}
    <Deployments {owner} {name} {refs} mayAsk={mayOpen} />
  {:else if tab === "releases" && rest[1] === "new" && refs && mayOpen}
    <NewRelease {owner} {name} {refs} />
  {:else if tab === "releases" && (!rest[1] || (rest[1] === "tag" && rest[2]))}
    <Releases
      {owner}
      {name}
      tag={rest[2] ? rest.slice(2).join("/") : null}
      mayWrite={mayOpen}
      mayRemove={mayChange() && repo.permission === "admin"}
    />
  {:else if tab === "settings" && repo.permission === "admin"}
    <Settings {owner} {name} {repo} changed={load} />
  {:else if refs}
    <p class="error">Nothing here.</p>
  {/if}
{:else}
  <p class="muted">Loading…</p>
{/if}
