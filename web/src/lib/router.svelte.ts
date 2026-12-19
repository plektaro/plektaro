// SPDX-License-Identifier: AGPL-3.0-or-later
// The web app routes by the address, as the server serves it for every path that is not a file of it, the API, the
// login or Git. Links within the app change the address without loading the page again.

function current() {
  return { path: location.pathname, query: new URLSearchParams(location.search) };
}

export const route = $state(current());

function update() {
  Object.assign(route, current());
}

/** Goes to `href`, a path of the app. */
export function go(href: string, replace = false) {
  if (replace) history.replaceState(null, "", href);
  else history.pushState(null, "", href);
  update();
  if (!replace) window.scrollTo(0, 0);
}

addEventListener("popstate", update);

// A plain click on a link of the app goes through history; the API (downloads) and the login load as pages.
document.addEventListener("click", (event) => {
  if (event.defaultPrevented || event.button !== 0 || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey)
    return;
  const link = (event.target as Element | null)?.closest?.("a");
  if (!link || link.target || link.hasAttribute("download") || link.origin !== location.origin) return;
  if (/^\/(api|auth)\//.test(link.pathname)) return;
  event.preventDefault();
  go(link.pathname + link.search + link.hash);
});

/** A path of the app from its parts, each encoded. */
export function href(parts: string[], query: Record<string, string | number | null | undefined> = {}) {
  const path = "/" + parts.filter((p) => p !== "").map(encodeURIComponent).join("/");
  const search = new URLSearchParams();
  for (const [key, value] of Object.entries(query)) if (value !== null && value !== undefined) search.set(key, String(value));
  const text = search.toString();
  return text ? `${path}?${text}` : path;
}
