// SPDX-License-Identifier: AGPL-3.0-or-later
// Addresses as GitHub has them. A work that came from there is full of them – in its README, its changelog, its issues –,
// and so are others that name it. With this server's name in place of github.com they lead to the same thing here.
// Those of commits, issues, pull requests and releases are the same anyway.

/** Where `rest`, the parts of an address after the repository, is here; null for an address of our own. `refs` are the
 * names of its branches and tags, `main` its default branch. */
export function fromGitHub(rest: string[], refs: string[], main: string): { parts: string[]; query: Record<string, string> } | null {
  const [what = "", ...more] = rest;
  if ((what === "blob" || what === "tree") && more.length > 0) {
    // A branch may have `/` in its name: the longest one that fits, else a commit or `HEAD`, the default branch.
    const whole = more.join("/");
    const fits = refs.filter((r) => whole === r || whole.startsWith(`${r}/`)).sort((a, b) => b.length - a.length);
    const ref = fits[0] ?? more[0] ?? "";
    const path = whole.slice(ref.length + 1).split("/").filter(Boolean);
    return { parts: ["src", ...path], query: ref === "HEAD" ? {} : { ref } };
  }
  if (what === "commits" && more.length > 0) return { parts: ["commits"], query: { ref: more.join("/") } };
  const ends = what === "compare" ? more.join("/").split(/\.{2,3}/) : [];
  if (ends.length === 2 && ends[0]) {
    return { parts: ["compare"], query: { base: ends[0], head: !ends[1] || ends[1] === "HEAD" ? main : ends[1] } };
  }
  // The newest is the first of the list.
  if (what === "releases" && more.length === 1 && more[0] === "latest") return { parts: ["releases"], query: {} };
  return null;
}
