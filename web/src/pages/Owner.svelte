<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
<script lang="ts">
  import { api } from "../lib/api";
  import type { components } from "../lib/api-types";
  import { href } from "../lib/router.svelte";
  import { session } from "../lib/session.svelte";
  import RepoList from "./RepoList.svelte";
  import Runners from "./Runners.svelte";

  type Repo = components["schemas"]["RepoView"];
  type Org = components["schemas"]["OrgView"];
  type Member = components["schemas"]["MemberView"];
  type Team = components["schemas"]["TeamView"];

  let { owner }: { owner: string } = $props();

  let repos = $state<Repo[] | null>(null);
  let org = $state<Org | null>(null);
  /** Only members see who else is one. */
  let members = $state<Member[] | null>(null);
  let teams = $state<Team[] | null>(null);
  let handle = $state("");
  let role = $state<"member" | "owner">("member");
  let error = $state("");

  async function load() {
    const { data } = await api.GET("/api/v1/repos");
    repos = (data ?? []).filter((repo) => repo.owner === owner);
    if (!session.accounts) return;
    const path = { params: { path: { org: owner } } };
    org = (await api.GET("/api/v1/orgs/{org}", path)).data ?? null;
    if (!org) return;
    members = (await api.GET("/api/v1/orgs/{org}/members", path)).data ?? null;
    teams = (await api.GET("/api/v1/orgs/{org}/teams", path)).data ?? null;
  }

  async function addMember(event: SubmitEvent) {
    event.preventDefault();
    const { error: problem } = await api.PUT("/api/v1/orgs/{org}/members/{handle}", {
      params: { path: { org: owner, handle } },
      body: { role },
    });
    error = problem?.error ?? "";
    if (!problem) handle = "";
    await load();
  }

  async function removeMember(who: string) {
    const { error: problem } = await api.DELETE("/api/v1/orgs/{org}/members/{handle}", {
      params: { path: { org: owner, handle: who } },
    });
    error = problem?.error ?? "";
    await load();
  }

  /** Whether the caller decides over the runners: the person themself, an owner of the organisation, or anyone on an
   *  open server. */
  const mine = $derived(!session.accounts || session.user?.handle === owner || org?.role === "owner");

  load();
</script>

<h1>{org?.name ?? owner}</h1>
{#if org}<p class="muted">Organisation {owner}{org.role ? ` – you are ${org.role === "owner" ? "an owner" : "a member"}` : ""}</p>{/if}

<h2>Repositories</h2>
{#if repos === null}
  <p class="muted">Loading…</p>
{:else if repos.length === 0}
  <p class="muted">None you may see.</p>
{:else}
  <RepoList {repos} owner />
{/if}

{#if members}
  <h2>Members</h2>
  <ul class="list">
    {#each members as member (member.handle)}
      <li>
        <a href={href([member.handle])}>{member.handle}</a>
        <span class="badge">{member.role}</span>
        <span class="grow"></span>
        {#if org?.role === "owner" || member.handle === session.user?.handle}
          <button onclick={() => removeMember(member.handle)}>
            {member.handle === session.user?.handle ? "Leave" : "Remove"}
          </button>
        {/if}
      </li>
    {/each}
  </ul>
  {#if org?.role === "owner"}
    <form class="row" onsubmit={addMember}>
      <input bind:value={handle} placeholder="Handle" aria-label="Handle" required />
      <select bind:value={role} aria-label="Role">
        <option value="member">Member</option>
        <option value="owner">Owner</option>
      </select>
      <button type="submit">Add</button>
    </form>
  {/if}
{/if}

{#if teams && teams.length > 0}
  <h2>Teams</h2>
  <ul class="list">
    {#each teams as team (team.name)}
      <li>
        <strong>{team.name}</strong>
        <span class="badge">{team.permission}</span>
        <span class="muted">
          {team.members.length} {team.members.length === 1 ? "member" : "members"} ·
          {team.all_repos ? "all repositories" : team.repos.join(", ") || "no repositories"}
        </span>
      </li>
    {/each}
  </ul>
{/if}
{#if mine}<Runners {owner} />{/if}
{#if error}<p class="error">{error}</p>{/if}
