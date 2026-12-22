<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->
<script lang="ts">
  import type { Signer } from "../lib/signer.svelte";

  let { signer, why }: { signer: Signer; why: string } = $props();
</script>

{#if signer.error}<p class="error">{signer.error}</p>{/if}
{#if !signer.seed}
  <p class="muted">{why} This browser has no key to sign with yet; its key stays here.</p>
  <div class="row"><button onclick={signer.make}>Make a key for this browser</button></div>
{:else if signer.key && !signer.holder}
  <p class="muted">
    This browser's key is not a key of the work yet. It becomes one when it is signed in: a person's first key by a
    member of the work, any further one by the person from a device the work knows –
  </p>
  <pre class="command">{signer.addKey}</pre>
  <div class="row">
    <button onclick={() => navigator.clipboard.writeText(signer.addKey)}>Copy</button>
    <button onclick={signer.load}>Check again</button>
    <span class="grow"></span>
    <button onclick={signer.forget}>Forget this key</button>
  </div>
{:else if signer.holder && !signer.signs}
  <p class="deleted">This browser holds a key of {signer.holder}, not yours: it signs nothing here.</p>
  <div class="row"><button onclick={signer.forget}>Forget this key</button></div>
{:else if signer.signs}
  <p class="muted">This browser signs as {signer.holder} (<span class="mono">{signer.key?.key.slice(7, 19)}</span>).</p>
{/if}
