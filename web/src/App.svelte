<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
<script lang="ts">
  import { api, CSRF } from "./lib/api";
  import { route } from "./lib/router.svelte";
  import { loadSession, mayChange, session } from "./lib/session.svelte";
  import Home from "./pages/Home.svelte";
  import Owner from "./pages/Owner.svelte";
  import Repository from "./pages/Repository.svelte";

  let handle = $state("");
  let error = $state("");

  /** The parts of the address, decoded; a part that is not valid stays as it is. */
  const parts = $derived(
    route.path
      .split("/")
      .filter(Boolean)
      .map((part) => {
        try {
          return decodeURIComponent(part);
        } catch {
          return part;
        }
      }),
  );

  async function choose(event: SubmitEvent) {
    event.preventDefault();
    const { error: problem } = await api.POST("/api/v1/user", { body: { handle } });
    error = problem?.error ?? "";
    await loadSession();
  }

  async function logout() {
    const answer = await fetch("/auth/logout", { method: "POST", headers: CSRF });
    const { next } = (await answer.json()) as { next: string | null };
    if (!next) return window.location.assign("/");
    // The provider ends its session too, and sends the browser back here.
    const url = new URL(next);
    url.searchParams.set("post_logout_redirect_uri", `${location.origin}/`);
    window.location.assign(url);
  }

  loadSession();
</script>

<header class="bar">
  <a class="brand" href="/"><img src="/favicon.svg" alt="" width="20" height="20" />plektaro</a>
  <span class="grow"></span>
  {#if session.user}
    <a href={`/${session.user.handle}`}>{session.user.handle}</a>
    <button onclick={logout}>Log out</button>
  {:else if session.login && !session.newcomer}
    <a href={`${session.login}?next=${encodeURIComponent(route.path)}`}>Log in</a>
  {/if}
</header>

<main>
  {#if session.backupProblem && mayChange()}
    <p class="panel" role="status">Please tell whoever runs this server: {session.backupProblem}.</p>
  {/if}
  {#if session.newcomer}
    <form class="panel" onsubmit={choose}>
      <p>Choose the handle of your account here – your repositories live under it.</p>
      <input bind:value={handle} placeholder="Your handle" aria-label="Handle" />
      <button type="submit">Make my account</button>
      {#if error}<p class="error">{error}</p>{/if}
    </form>
  {/if}

  {#if !session.loaded}
    <p class="muted">Loading…</p>
  {:else if parts.length === 0}
    <Home />
  {:else if parts.length === 1}
    {#key parts[0]}<Owner owner={parts[0] ?? ""} />{/key}
  {:else}
    {#key `${parts[0]}/${parts[1]}`}
      <Repository owner={parts[0] ?? ""} name={parts[1] ?? ""} rest={parts.slice(2)} />
    {/key}
  {/if}
</main>

<footer class="foot">
  <a href="/licenses.txt" target="_blank" rel="noopener">Licences</a>
</footer>
