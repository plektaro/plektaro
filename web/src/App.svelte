<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
<script lang="ts">
  import { api, CSRF } from "./lib/api";
  import type { components } from "./lib/api-types";

  type Item = components["schemas"]["ItemView"];
  type User = components["schemas"]["UserView"];

  /** Where to log in, if the server has accounts and a provider. */
  let login = $state<string | null>(null);
  let user = $state<User | null>(null);
  /** Logged in at the provider, without an account here yet. */
  let newcomer = $state(false);
  let handle = $state("");

  let items = $state<Item[]>([]);
  let title = $state("");
  let error = $state("");

  async function load() {
    const { data } = await api.GET("/api/v1/items");
    items = data ?? [];
  }

  async function add(event: SubmitEvent) {
    event.preventDefault();
    const { error: problem } = await api.POST("/api/v1/items", { body: { title } });
    error = problem?.error ?? "";
    if (!problem) title = "";
    await load();
  }

  async function remove(id: number) {
    await api.DELETE("/api/v1/items/{id}", { params: { path: { id } } });
    await load();
  }

  async function account() {
    const { data: server } = await api.GET("/api/v1/server");
    login = server?.login ?? null;
    // Only a provider gives a browser a session; without one there is nothing to ask.
    if (!server?.accounts || login === null) return;
    const { data, response } = await api.GET("/api/v1/user");
    user = data ?? null;
    newcomer = response.status === 404;
  }

  async function choose(event: SubmitEvent) {
    event.preventDefault();
    const { error: problem } = await api.POST("/api/v1/user", { body: { handle } });
    error = problem?.error ?? "";
    await account();
  }

  async function logout() {
    const answer = await fetch("/auth/logout", { method: "POST", headers: CSRF });
    const { next } = (await answer.json()) as { next: string | null };
    window.location.assign(next ?? "/");
  }

  account();
  load();
</script>

<main>
  <header>
    <h1>plektaro</h1>
    {#if user}
      <span>{user.handle} <button onclick={logout}>Log out</button></span>
    {:else if login && !newcomer}
      <a href={`${login}?next=/`}>Log in</a>
    {/if}
  </header>
  {#if newcomer}
    <form onsubmit={choose}>
      <input bind:value={handle} placeholder="Your handle" aria-label="Handle" />
      <button type="submit">Make my account</button>
    </form>
  {/if}
  <form onsubmit={add}>
    <input bind:value={title} placeholder="A new item" aria-label="Title" />
    <button type="submit">Add</button>
  </form>
  {#if error}<p class="error">{error}</p>{/if}
  <ul>
    {#each items as item (item.id)}
      <li>{item.title} <button onclick={() => remove(item.id)}>Delete</button></li>
    {/each}
  </ul>
</main>
