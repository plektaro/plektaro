<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
<script lang="ts">
  import { api } from "../lib/api";
  import type { components } from "../lib/api-types";
  import { ago, short, when } from "../lib/format";
  import { href } from "../lib/router.svelte";
  import * as sdk from "../lib/sdk";
  import { mayChange } from "../lib/session.svelte";
  import { Signer } from "../lib/signer.svelte";
  import SharedJob from "./SharedJob.svelte";
  import SigningKey from "./SigningKey.svelte";

  type All = components["schemas"]["DeploymentsView"];
  type Deployment = components["schemas"]["DeploymentView"];
  type Refs = components["schemas"]["RefsView"];

  let { owner, name, refs, mayAsk }: { owner: string; name: string; refs: Refs; mayAsk: boolean } = $props();

  // svelte-ignore state_referenced_locally
  const signer = new Signer(owner, name);
  let all = $state<All | null>(null);
  let error = $state("");
  let busy = $state(false);
  let environment = $state("");
  // svelte-ignore state_referenced_locally
  let commit = $state(refs.branches.find((b) => b.name === refs.default)?.commit ?? "");

  const states = {
    waiting: "waiting for approval",
    approved: "approved",
    done: "deployed",
    failed: "failed",
    unknown: "cannot be told",
  };

  function at() {
    return { params: { path: { owner, name } } };
  }

  async function load() {
    const { data, error: problem } = await api.GET("/api/v1/repos/{owner}/{name}/deployments", at());
    all = data ?? null;
    if (problem) error = problem.error;
    environment ||= all?.environments[0]?.name ?? "";
  }

  /** The caller's approval of a deployment that is not withdrawn: the latest. */
  function mine(deployment: Deployment) {
    return deployment.approvals.findLast((a) => a.signer === signer.holder && !a.withdrawn) ?? null;
  }

  /** Whether this browser's person may approve it, and has not, or no longer counts. */
  function mayApprove(deployment: Deployment) {
    const rule = all?.environments.find((e) => e.name === deployment.environment);
    if (!signer.signs || !signer.holder || !rule) return false;
    if (!rule.approvers.includes(signer.holder)) return false;
    if (!rule.requester_counts && deployment.requester === signer.holder) return false;
    return deployment.state === "waiting" && (!mine(deployment) || deployment.reasons.some((r) => r.includes(mine(deployment)!.id)));
  }

  /** Signs `payload`, sends it with `send`, and shows what came of it. */
  async function record(
    payload: Record<string, unknown>,
    send: (body: { record: string }) => Promise<{ error?: { error: string } }>,
    check?: (records: string[]) => Promise<void>,
  ) {
    busy = true;
    error = "";
    try {
      const { error: problem } = await send({ record: await signer.sign(payload, check) });
      error = problem?.error ?? "";
    } catch (problem) {
      error = String(problem);
    }
    await load();
    busy = false;
  }

  function ask(event: SubmitEvent) {
    event.preventDefault();
    record({ kind: "deployment_request", environment, commit: `git:${commit}` }, (body) =>
      api.POST("/api/v1/repos/{owner}/{name}/deployments", { ...at(), body }),
    );
  }

  /** The files a deployment is handed, as one text to compare. */
  function files(results: Deployment["results"]) {
    return JSON.stringify(results.map(({ job, name, sha256 }) => [job, name, sha256]));
  }

  /** Approves what is shown here: the signed request must say the same, or nothing is signed. */
  function approve(shown: Deployment) {
    const request = shown.id;
    record(
      { kind: "approval", request },
      (body) =>
        api.POST("/api/v1/repos/{owner}/{name}/deployments/{request}/approvals", {
          params: { path: { owner, name, request } },
          body,
        }),
      async (records) => {
        const signed = await sdk.deployment(records, request);
        if (
          signed.environment !== shown.environment ||
          signed.commit !== `git:${shown.commit}` ||
          signed.requester !== shown.requester ||
          files(signed.results) !== files(shown.results)
        )
          throw new Error("The server shows something else than the signed request says: nothing was approved.");
      },
    );
  }

  function withdraw(request: string, approval: string) {
    record({ kind: "approval_withdrawn", approval }, (body) =>
      api.POST("/api/v1/repos/{owner}/{name}/deployments/{request}/withdrawals", {
        params: { path: { owner, name, request } },
        body,
      }),
    );
  }

  load();
  if (mayChange()) signer.load();
</script>

{#if error}<p class="error">{error}</p>{/if}
{#if all === null}
  {#if !error}<p class="muted">Loading…</p>{/if}
{:else if all.environments.length === 0 && all.deployments.length === 0}
  <p class="panel muted">The rules of this repository's work name no environments to deploy to.</p>
{:else}
  {#if mayChange()}
    <section class="panel stack">
      <h2>Signing</h2>
      <SigningKey {signer} why="Requests and approvals are signed by a person's key." />
      {#if signer.signs && mayAsk && all.environments.length > 0}
        <form class="row" onsubmit={ask}>
          <label>
            Deploy
            <select bind:value={commit} aria-label="What to deploy">
              {#each refs.branches as branch (branch.name)}<option value={branch.commit}>{branch.name}</option>{/each}
              {#each refs.tags as tag (tag.name)}<option value={tag.commit}>{tag.name}</option>{/each}
            </select>
          </label>
          <label>
            to
            <select bind:value={environment} aria-label="Environment">
              {#each all.environments as e (e.name)}<option value={e.name}>{e.name}</option>{/each}
            </select>
          </label>
          <button type="submit" disabled={busy || !commit}>Ask for it</button>
        </form>
      {/if}
    </section>
  {/if}

  {#each all.deployments as deployment (deployment.id)}
    {@const own = mine(deployment)}
    {@const over = deployment.state === "done" || deployment.state === "failed"}
    <section class="panel deployment">
      <p class="row">
        <strong>{deployment.environment}</strong>
        <a class="mono" href={href([owner, name, "commit", deployment.commit])}>{short(deployment.commit)}</a>
        <span class={`badge deploy-${deployment.state}`}>{states[deployment.state]}</span>
        <span class="grow"></span>
        <span class="muted" title={when(deployment.created)}>
          {deployment.requester} asked {ago(deployment.created)}
        </span>
        {#if deployment.run}
          <!-- The run says where it is: only a link of the web is one. -->
          {#if /^https?:\/\//.test(deployment.run.url)}
            <a href={deployment.run.url} rel="noreferrer nofollow">Run {deployment.run.id}</a>
          {:else}
            <span class="muted">Run {deployment.run.id}</span>
          {/if}
        {/if}
      </p>
      {#if deployment.results.length > 0}
        <ul class="list" aria-label="The files it is handed">
          {#each deployment.results as built (`${built.job}/${built.name}`)}
            <li>
              <span class="mono">{built.job}/{built.name}</span>
              <span class="muted mono digest" title="SHA-256">{built.sha256}</span>
            </li>
          {/each}
        </ul>
      {/if}
      {#each deployment.shared as shared (`${shared.repository} ${shared.commit} ${shared.job}`)}
        <p><SharedJob {shared} /></p>
      {/each}
      {#each deployment.approvals as approval (approval.id)}
        <p class:outdated={approval.withdrawn}>
          {approval.signer} approved <span class="muted" title={when(approval.created)}>{ago(approval.created)}</span>
          {#if approval.withdrawn}<span class="muted">– withdrawn</span>{/if}
        </p>
      {/each}
      {#if !over}
        <ul class="muted reasons">
          {#each deployment.reasons as reason}<li>{reason}</li>{/each}
        </ul>
        {#if mayApprove(deployment) || own}
          <div class="row">
            {#if mayApprove(deployment)}
              <button onclick={() => approve(deployment)} disabled={busy}>Approve</button>
            {/if}
            {#if own}
              <button onclick={() => withdraw(deployment.id, own.id)} disabled={busy}>Withdraw my approval</button>
            {/if}
          </div>
        {/if}
      {/if}
    </section>
  {:else}
    <p class="muted">Nothing has been deployed yet.</p>
  {/each}

  {#if all.environments.length > 0}
    <h2>Environments</h2>
    <ul class="list">
      {#each all.environments as e (e.name)}
        <li>
          <span>
            <strong>{e.name}</strong>
            <span class="muted">takes commits of <span class="mono">{e.commits}</span></span>
          </span>
          <span class="muted">
            {e.threshold} of {e.group} ({e.approvers.join(", ") || "no one"}){e.requester_counts ? "" : ", not who asked"}{e.valid_for
              ? `, for ${e.valid_for}`
              : ""}
          </span>
        </li>
      {/each}
    </ul>
  {/if}
{/if}
