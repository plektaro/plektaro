// SPDX-License-Identifier: AGPL-3.0-or-later
// Its source maps say what is in it (scripts/licenses.py).
// The web app is built into crates/plektaro-api/web/, which that crate embeds and packs for crates.io. In development, `pnpm dev` serves it and passes
// /api on to a `plektaro serve` running on the usual port.
import { defineConfig } from "vite";
import { svelte } from "@sveltejs/vite-plugin-svelte";

export default defineConfig({
  plugins: [svelte()],
  build: { outDir: "../crates/plektaro-api/web", emptyOutDir: true, assetsInlineLimit: 0, sourcemap: true },
  server: { proxy: { "/api": "http://127.0.0.1:18100" } },
});
