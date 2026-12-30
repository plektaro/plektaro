// SPDX-License-Identifier: AGPL-3.0-or-later
//! From SHA-1 to SHA-256: every object of a fetched repository written anew, with the ids in it translated, as Git's own
//! plan for the transition has it (`Documentation/technical/hash-function-transition`). Files, names, times and messages
//! stay to the byte. Git has no program for it yet: `fast-export` loses what it does not know.
//!
//! A signature is of the object with its SHA-1 ids. It is kept where Git looks for one of the other format – the header
//! `gpgsig`, not `gpgsig-sha256` –, so the old object can still be made from the new one and checked; Git does not
//! count it for the new one.
//!
//! A submodule is a commit of another repository, whose new id only the conversion of that one tells. One that is not
//! known becomes the old id followed by zeros: what it was can still be read.

use std::{
    collections::HashMap,
    io::{BufRead, BufReader, BufWriter, Read, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, ChildStdout, Stdio},
};

use kernoid_codec::deflate::{Deflater, zlib};
use plektaro_core::Repo;
use sha2::{Digest, Sha256};

use crate::{
    GitError, Repositories,
    import::{Fetched, commits, object_len},
    log::{LOG_REF, MERGED_REFS},
    std_git,
};

/// The id of a SHA-1 object.
pub type Old = [u8; 20];
/// The id of a SHA-256 object.
pub type New = [u8; 32];

/// The largest object but a file that is read: a tree with some hundred thousand entries.
const LARGEST: u64 = 256 << 20;

/// What a conversion did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Converted {
    /// The commits and annotated tags, by their old ids and what they are called now, in hexadecimal.
    pub ids: Vec<(String, String)>,
    /// The commits of submodules whose new ids are not known.
    pub submodules: Vec<String>,
    /// The commits, by their new ids, that carry a tag which still names old ones.
    pub old_tags: Vec<String>,
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Reads an id in lower-case hexadecimal.
pub fn id<const N: usize>(text: &[u8]) -> Option<[u8; N]> {
    let digit = |b: u8| match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        _ => None,
    };
    let mut bytes = [0; N];
    if text.len() != 2 * N {
        return None;
    }
    for (byte, pair) in bytes.iter_mut().zip(text.chunks(2)) {
        *byte = digit(pair[0])? << 4 | digit(pair[1])?;
    }
    Some(bytes)
}

fn broken(what: impl std::fmt::Display) -> GitError {
    GitError::Git(format!("the repository cannot be converted: {what}"))
}

/// The kinds of objects, by their numbers in a pack.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Commit = 1,
    Tree = 2,
    Blob = 3,
    Tag = 4,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Kind::Commit => "commit",
            Kind::Tree => "tree",
            Kind::Blob => "blob",
            Kind::Tag => "tag",
        }
    }
}

/// A git that is running, ended when dropped.
struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Objects as git reads them, asked for by id.
pub(crate) struct Source {
    _git: Running,
    ask: Option<ChildStdin>,
    answers: BufReader<ChildStdout>,
}

impl Source {
    pub(crate) fn open(folder: &Path) -> Result<Self, GitError> {
        let mut command = std_git();
        command.arg("-C").arg(folder).args(["--no-replace-objects", "cat-file", "--batch"]);
        let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn()?;
        let (ask, answers) = (child.stdin.take(), child.stdout.take().expect("a pipe"));
        Ok(Source { _git: Running(child), ask, answers: BufReader::with_capacity(1 << 16, answers) })
    }

    /// Asks for all of `ids` at once; the answers come in their order.
    pub(crate) fn ask_all<const N: usize>(
        &mut self,
        ids: Vec<[u8; N]>,
    ) -> std::thread::JoinHandle<std::io::Result<()>> {
        let ask = self.ask.take().expect("asked once");
        std::thread::spawn(move || {
            let mut ask = BufWriter::new(ask);
            ids.iter().try_for_each(|id| writeln!(ask, "{}", hex(id)))?;
            ask.flush()
        })
    }

    /// The size of the next answer, which must be the object `id` of this kind.
    fn head(&mut self, id: &[u8], kind: Kind) -> Result<u64, GitError> {
        let mut line = String::new();
        self.answers.read_line(&mut line)?;
        let size = line.trim_end().strip_prefix(&format!("{} {} ", hex(id), kind.name()));
        size.and_then(|size| size.parse().ok()).ok_or_else(|| broken(format!("no {} {}", kind.name(), hex(id))))
    }

    /// The line feed after an object.
    fn end(&mut self) -> Result<(), GitError> {
        let mut end = [0];
        self.answers.read_exact(&mut end)?;
        Ok(())
    }

    /// The next answer, whole.
    pub(crate) fn whole(&mut self, id: &[u8], kind: Kind) -> Result<Vec<u8>, GitError> {
        let size = self.head(id, kind)?;
        if size > LARGEST {
            return Err(broken(format!("{} is larger than {LARGEST} bytes", hex(id))));
        }
        let mut content = vec![0; size as usize];
        self.answers.read_exact(&mut content)?;
        self.end()?;
        Ok(content)
    }

    fn get(&mut self, id: &Old, kind: Kind) -> Result<Vec<u8>, GitError> {
        writeln!(self.ask.as_mut().expect("not asked at once"), "{}", hex(id))?;
        self.whole(id, kind)
    }
}

/// What is written, hashed on its way.
struct Hashed<W> {
    out: W,
    hash: Sha256,
}

impl<W: Write> Write for Hashed<W> {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        let written = self.out.write(bytes)?;
        self.hash.update(&bytes[..written]);
        Ok(written)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.out.flush()
    }
}

/// Adler-32 (RFC 1950) of what comes in parts.
struct Adler(u32, u32);

impl Adler {
    fn update(&mut self, bytes: &[u8]) {
        // The most bytes before the sums could overflow.
        for part in bytes.chunks(5552) {
            for byte in part {
                self.0 += u32::from(*byte);
                self.1 += self.0;
            }
            self.0 %= 65521;
            self.1 %= 65521;
        }
    }
}

/// A pack (gitformat-pack), read by `git index-pack`, which checks every object and names it itself.
struct Pack {
    git: Running,
    out: Hashed<BufWriter<ChildStdin>>,
    left: usize,
}

impl Pack {
    fn open(folder: &Path, objects: usize) -> Result<Self, GitError> {
        let count = u32::try_from(objects).map_err(|_| broken("too many objects"))?;
        let mut command = std_git();
        command.arg("-C").arg(folder).args(["index-pack", "--stdin"]);
        let mut child = command.stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::piped()).spawn()?;
        let out = BufWriter::with_capacity(1 << 16, child.stdin.take().expect("a pipe"));
        let mut pack = Pack { git: Running(child), out: Hashed { out, hash: Sha256::new() }, left: objects };
        pack.out.write_all(b"PACK\0\0\0\x02")?;
        pack.out.write_all(&count.to_be_bytes())?;
        Ok(pack)
    }

    fn begin(&mut self, kind: Kind, size: u64) -> Result<Sha256, GitError> {
        self.left = self.left.checked_sub(1).ok_or_else(|| broken("more objects than counted"))?;
        let (mut byte, mut rest) = ((kind as u8) << 4 | (size & 15) as u8, size >> 4);
        while rest > 0 {
            self.out.write_all(&[byte | 0x80])?;
            (byte, rest) = ((rest & 0x7f) as u8, rest >> 7);
        }
        self.out.write_all(&[byte])?;
        let mut id = Sha256::new();
        id.update(format!("{} {size}\0", kind.name()));
        Ok(id)
    }

    /// Adds an object, and says what it is called.
    fn add(&mut self, kind: Kind, content: &[u8]) -> Result<New, GitError> {
        let mut id = self.begin(kind, content.len() as u64)?;
        id.update(content);
        self.out.write_all(&zlib::deflate(content))?;
        Ok(id.finalize().into())
    }

    /// Adds a file of `size` bytes as it is read, however large it is.
    fn add_file(&mut self, size: u64, from: &mut impl Read) -> Result<New, GitError> {
        let mut id = self.begin(Kind::Blob, size)?;
        self.out.write_all(&[0x78, 0x9C])?;
        let (mut adler, mut deflater) = (Adler(1, 0), Deflater::new(&mut self.out));
        let (mut left, mut part) = (size, vec![0; 1 << 16]);
        while left > 0 {
            let take = left.min(part.len() as u64) as usize;
            from.read_exact(&mut part[..take])?;
            id.update(&part[..take]);
            adler.update(&part[..take]);
            deflater.write_all(&part[..take])?;
            left -= take as u64;
        }
        deflater.finish()?;
        self.out.write_all(&(adler.1 << 16 | adler.0).to_be_bytes())?;
        Ok(id.finalize().into())
    }

    fn finish(self) -> Result<(), GitError> {
        let Pack { mut git, out: Hashed { mut out, hash }, left } = self;
        if left > 0 {
            return Err(broken(format!("{left} objects are missing")));
        }
        out.write_all(&hash.finalize())?;
        out.flush()?;
        // Closes the pipe: git has all of it.
        drop(out);
        let mut said = String::new();
        let _ = git.0.stderr.take().expect("a pipe").read_to_string(&mut said);
        match git.0.wait()?.success() {
            true => Ok(()),
            false => Err(broken(said.trim())),
        }
    }
}

/// The new ids, of what is converted and of the submodules' commits known from elsewhere.
struct Ids<'a> {
    done: HashMap<Old, New>,
    elsewhere: &'a HashMap<Old, New>,
    unknown: std::collections::BTreeSet<Old>,
}

impl Ids<'_> {
    fn of(&self, old: &Old) -> Result<&New, GitError> {
        self.done.get(old).ok_or_else(|| broken(format!("it names {}, which it does not have", hex(old))))
    }

    /// The new id for one written in hexadecimal, in hexadecimal.
    fn of_text(&self, old: &[u8]) -> Result<String, GitError> {
        let read = id(&old.to_ascii_lowercase());
        let old = read.ok_or_else(|| broken(format!("not an id: {:?}", String::from_utf8_lossy(old))))?;
        Ok(hex(self.of(&old)?))
    }

    fn of_submodule(&mut self, old: &Old) -> New {
        if let Some(new) = self.elsewhere.get(old) {
            return *new;
        }
        self.unknown.insert(*old);
        let mut new = [0; 32];
        new[..20].copy_from_slice(old);
        new
    }
}

/// An entry of a tree: its mode and name with the NUL after them, and the id.
struct Entry<'a> {
    text: &'a [u8],
    id: Old,
}

impl Entry<'_> {
    /// What the mode says it is, as git reads it: old programs wrote zeros before it, or permissions into it.
    fn kind(&self) -> u32 {
        let digits = self.text.iter().take_while(|b| **b != b' ');
        digits.fold(0u32, |mode, b| mode << 3 | u32::from(b & 7)) & 0o170_000
    }

    fn is_tree(&self) -> bool {
        self.kind() == 0o040_000
    }

    fn is_submodule(&self) -> bool {
        self.kind() == 0o160_000
    }
}

fn entries(mut tree: &[u8]) -> Result<Vec<Entry<'_>>, GitError> {
    let mut found = Vec::new();
    while !tree.is_empty() {
        let end = tree.iter().position(|b| *b == 0).map(|at| at + 1);
        let (end, id) = end.and_then(|end| Some((end, tree.get(end..end + 20)?))).ok_or_else(|| broken("a tree"))?;
        found.push(Entry { text: &tree[..end], id: id.try_into().expect("20 bytes") });
        tree = &tree[end + 20..];
    }
    Ok(found)
}

/// Where the header of a commit or a tag ends: at the empty line, or at the end.
fn header_end(content: &[u8]) -> usize {
    content.windows(2).position(|pair| pair == b"\n\n").map_or(content.len(), |at| at + 1)
}

/// Lines with their line feeds.
fn lines(text: &[u8]) -> impl Iterator<Item = &[u8]> {
    text.split_inclusive(|b| *b == b'\n')
}

/// Appends a header of several lines, each after the first begun with a space.
fn fold(out: &mut Vec<u8>, key: &str, value: &[u8]) {
    out.extend(key.as_bytes());
    for line in lines(value) {
        out.push(b' ');
        out.extend(line);
    }
    if !value.ends_with(b"\n") {
        out.push(b'\n');
    }
}

/// The commit with new ids, and whether all of it has them: a tag it carries with it, of a merge, may name what is not
/// there – no one but a reader of signatures looks at it, so it stays as it was.
fn commit(old: &[u8], ids: &Ids<'_>) -> Result<(Vec<u8>, bool), GitError> {
    let (header, message) = old.split_at(header_end(old));
    let mut new = Vec::with_capacity(old.len() + 128);
    let mut lines = lines(header).peekable();
    // Git reads the tree and the parents before the author only.
    let (mut begins, mut whole) = (true, true);
    while let Some(line) = lines.next() {
        let line_of = |key: &str| line.strip_prefix(key.as_bytes()).and_then(|rest| rest.strip_suffix(b"\n"));
        let named = ["tree ", "parent "].iter().find_map(|key| Some((key, line_of(key)?)));
        begins &= named.is_some();
        if let Some((key, old)) = named.filter(|_| begins) {
            new.extend(format!("{key}{}\n", ids.of_text(old)?).into_bytes());
        } else if let Some(first) = line.strip_prefix(b"mergetag ") {
            // The tag that was merged, whole.
            let mut merged = first.to_vec();
            while let Some(more) = lines.next_if(|line| line.starts_with(b" ")) {
                merged.extend(&more[1..]);
            }
            let converted = tag(&merged, ids);
            whole &= converted.is_ok();
            fold(&mut new, "mergetag", &converted.unwrap_or(merged));
        } else {
            new.extend(line);
        }
    }
    new.extend(message);
    Ok((new, whole))
}

/// How the signature at the end of a tag begins.
const SIGNATURES: [&str; 4] = [
    "-----BEGIN PGP SIGNATURE-----",
    "-----BEGIN PGP MESSAGE-----",
    "-----BEGIN SIGNED MESSAGE-----",
    "-----BEGIN SSH SIGNATURE-----",
];

fn tag(old: &[u8], ids: &Ids<'_>) -> Result<Vec<u8>, GitError> {
    let end = old.iter().position(|b| *b == b'\n').unwrap_or(old.len());
    let object = old[..end].strip_prefix(b"object ").ok_or_else(|| broken("a tag of nothing"))?;
    let mut new = format!("object {}", ids.of_text(object)?).into_bytes();
    // As git finds it: from the last line that begins one.
    let (mut at, mut signed) = (0, old.len());
    for line in lines(old) {
        if SIGNATURES.iter().any(|begin| line.starts_with(begin.as_bytes())) {
            signed = at;
        }
        at += line.len();
    }
    let (said, signature) = old.split_at(signed);
    let header = header_end(said);
    new.extend(&said[end..header]);
    if !signature.is_empty() {
        fold(&mut new, "gpgsig", signature);
    }
    new.extend(&said[header..]);
    Ok(new)
}

/// The records of a work's log name commits by their old ids, and are signed: they say nothing about the new ones.
const NOT_THE_LOG: &str = "--exclude=refs/plektaro/log*";

/// Every object the references reach, but for a work's log: commits with those they follow before them, then the rest.
fn reachable(folder: &Path) -> Result<Vec<(Kind, Old)>, GitError> {
    let start = |args: &[&str], stdin: Stdio| {
        let mut command = std_git();
        command.arg("-C").arg(folder).arg("--no-replace-objects").args(args);
        command.stdin(stdin).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().map(Running)
    };
    let all = ["rev-list", NOT_THE_LOG, "--all", "--topo-order", "--reverse", "--objects", "--no-object-names"];
    let mut list = start(&all, Stdio::null())?;
    let listed = list.0.stdout.take().expect("a pipe");
    let mut check = start(&["cat-file", "--buffer", "--batch-check=%(objectname) %(objecttype)"], listed.into())?;
    let mut found = Vec::new();
    for line in BufReader::new(check.0.stdout.take().expect("a pipe")).lines() {
        let line = line?;
        let (old, kind) = line.split_once(' ').ok_or_else(|| broken(&line))?;
        let kinds = [Kind::Commit, Kind::Tree, Kind::Blob, Kind::Tag];
        let kind = kinds.into_iter().find(|k| k.name() == kind).ok_or_else(|| broken(&line))?;
        found.push((kind, id(old.as_bytes()).ok_or_else(|| broken(&line))?));
    }
    match list.0.wait()?.success() && check.0.wait()?.success() {
        true => Ok(found),
        false => Err(broken("git cannot list its objects")),
    }
}

/// Writes every object of the SHA-1 repository `from` into the empty SHA-256 repository `to`.
fn objects(from: &Path, to: &Path, elsewhere: &HashMap<Old, New>) -> Result<(Converted, HashMap<Old, New>), GitError> {
    let all = reachable(from)?;
    let of = |kind: Kind| all.iter().filter(move |(k, _)| *k == kind).map(|(_, id)| *id).collect::<Vec<_>>();
    let mut pack = Pack::open(to, all.len())?;
    let mut ids = Ids { done: HashMap::with_capacity(all.len()), elsewhere, unknown: Default::default() };

    let files = of(Kind::Blob);
    let mut source = Source::open(from)?;
    let asked = source.ask_all(files.clone());
    for old in &files {
        let size = source.head(old, Kind::Blob)?;
        let new = pack.add_file(size, &mut source.answers)?;
        source.end()?;
        ids.done.insert(*old, new);
    }
    asked.join().map_err(|_| broken("a task failed"))??;

    let mut source = Source::open(from)?;
    for root in of(Kind::Tree) {
        let mut open = vec![root];
        while let Some(old) = open.last().copied() {
            if ids.done.contains_key(&old) {
                open.pop();
                continue;
            }
            let content = source.get(&old, Kind::Tree)?;
            let entries = entries(&content)?;
            let before = open.len();
            open.extend(entries.iter().filter(|e| e.is_tree() && !ids.done.contains_key(&e.id)).map(|e| e.id));
            if open.len() > before {
                continue;
            }
            let mut tree = Vec::with_capacity(content.len() + 12 * entries.len());
            for entry in &entries {
                tree.extend(entry.text);
                match entry.is_submodule() {
                    true => tree.extend(ids.of_submodule(&entry.id)),
                    false => tree.extend(ids.of(&entry.id)?),
                }
            }
            let new = pack.add(Kind::Tree, &tree)?;
            ids.done.insert(old, new);
            open.pop();
        }
    }

    let mut converted = Converted::default();
    let commits = of(Kind::Commit);
    let mut source = Source::open(from)?;
    let asked = source.ask_all(commits.clone());
    for old in &commits {
        let (content, whole) = commit(&source.whole(old, Kind::Commit)?, &ids)?;
        let new = pack.add(Kind::Commit, &content)?;
        if !whole {
            converted.old_tags.push(hex(&new));
        }
        ids.done.insert(*old, new);
        converted.ids.push((hex(old), hex(&new)));
    }
    asked.join().map_err(|_| broken("a task failed"))??;

    let mut source = Source::open(from)?;
    for root in of(Kind::Tag) {
        // A tag may be of a tag.
        let mut open = vec![root];
        while let Some(old) = open.last().copied() {
            if ids.done.contains_key(&old) {
                open.pop();
                continue;
            }
            let content = source.get(&old, Kind::Tag)?;
            let of = content.strip_prefix(b"object ").and_then(|rest| id::<20>(rest.get(..40)?));
            let of = of.ok_or_else(|| broken(format!("the tag {}", hex(&old))))?;
            if !ids.done.contains_key(&of) && content[48..].starts_with(b"type tag\n") {
                open.push(of);
                continue;
            }
            let new = pack.add(Kind::Tag, &tag(&content, &ids)?)?;
            ids.done.insert(old, new);
            converted.ids.push((hex(&old), hex(&new)));
            open.pop();
        }
    }
    pack.finish()?;
    converted.submodules = ids.unknown.iter().map(|old| hex(old)).collect();
    Ok((converted, ids.done))
}

/// The references of `from`, at the new ids, in `to`.
fn references(from: &Path, to: &Path, ids: &HashMap<Old, New>) -> Result<(), GitError> {
    let mut list = std_git();
    let output = list.arg("-C").arg(from).args(["for-each-ref", "--format=%(objectname) %(refname)"]).output()?;
    // Each once: two refs may keep the same commit.
    let mut wanted = std::collections::BTreeMap::new();
    for line in lines(&output.stdout) {
        let line = line.strip_suffix(b"\n").unwrap_or(line);
        let (old, name) = line.split_at_checked(41).ok_or_else(|| broken("a reference"))?;
        if name.starts_with(LOG_REF.as_bytes()) {
            continue;
        }
        let new =
            id(&old[..40]).and_then(|old| ids.get(&old)).map(|new| hex(new)).ok_or_else(|| broken("a reference"))?;
        // These have the name of what they keep.
        let name = match name.starts_with(MERGED_REFS.as_bytes()) {
            true => format!("{MERGED_REFS}{new}").into_bytes(),
            false => name.to_vec(),
        };
        wanted.insert(name, new);
    }
    let updates: Vec<u8> = wanted
        .iter()
        .flat_map(|(name, new)| [b"create ", name.as_slice(), b" ", new.as_bytes(), b"\n"].concat())
        .collect();
    update_refs(to, &updates)?;
    match output.status.success() {
        true => Ok(()),
        false => Err(broken("git cannot list its references")),
    }
}

fn update_refs(folder: &Path, updates: &[u8]) -> Result<(), GitError> {
    let mut update = std_git();
    update.arg("-C").arg(folder).args(["update-ref", "--stdin"]);
    let mut child = update.stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::piped()).spawn()?;
    // If git ends early, it says why.
    let _ = child.stdin.take().expect("a pipe").write_all(updates);
    let done = child.wait_with_output()?;
    match done.status.success() {
        true => Ok(()),
        false => Err(broken(String::from_utf8_lossy(&done.stderr).trim())),
    }
}

/// Lets a ref keep each of `ids` that is a commit no other ref reaches, so that it is converted, too.
fn keep(folder: &Path, ids: Vec<String>) -> Result<(), GitError> {
    let there = commits(folder, ids)?;
    if there.is_empty() {
        return Ok(());
    }
    let mut list = std_git();
    list.arg("-C").arg(folder).args(["rev-list", "--stdin"]);
    let mut child = list.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn()?;
    let mut stdin = child.stdin.take().expect("a pipe");
    let asked: String = there.iter().map(|id| format!("{id}\n")).collect();
    // Only then what is left out: `--not` turns around what follows it.
    let writer =
        std::thread::spawn(move || stdin.write_all(format!("{asked}--not\n{NOT_THE_LOG}\n--all\n").as_bytes()));
    let output = child.wait_with_output()?;
    let _ = writer.join();
    if !output.status.success() {
        return Err(broken("git cannot tell what its branches reach"));
    }
    let lost = String::from_utf8_lossy(&output.stdout).into_owned();
    let refs: String =
        lost.lines().filter(|id| there.contains(*id)).map(|id| format!("update {MERGED_REFS}{id} {id}\n")).collect();
    update_refs(folder, refs.as_bytes())
}

/// The file in a repository converted in its place that says what its commits were called, until whoever else knows
/// them by those names has the new ones ([`Repositories::convert_done`]).
const NAMES: &str = "plektaro-former-ids";

impl Repositories {
    /// The fetched SHA-1 repository as a SHA-256 one. `submodules` has the new ids of commits converted before.
    pub async fn convert(
        &self,
        fetched: Fetched,
        submodules: HashMap<Old, New>,
    ) -> Result<(Fetched, Converted), GitError> {
        self.converted(fetched.folder.clone(), submodules).await
    }

    async fn converted(&self, from: PathBuf, submodules: HashMap<Old, New>) -> Result<(Fetched, Converted), GitError> {
        let head = crate::git().arg("-C").arg(&from).args(["symbolic-ref", "HEAD"]).output().await?;
        let head = String::from_utf8_lossy(&head.stdout).trim().to_owned();
        let new = self.beside("sha256", "sha256").await?;
        let to = new.folder.clone();
        let converted = blocking(move || {
            let (converted, ids) = objects(&from, &to, &submodules)?;
            references(&from, &to, &ids)?;
            Ok(converted)
        });
        let converted = converted.await?;
        new.run(&["symbolic-ref", "HEAD", &head]).await?;
        // Every object was written whole: like this they take the room they did before.
        new.run(&["repack", "-a", "-d", "-F", "-q"]).await?;
        Ok((new, converted))
    }

    /// Where a repository converted in its place stays as it was.
    pub fn as_it_was(&self, repo: &Repo) -> PathBuf {
        self.root.join(".plektaro").join("converted").join(&repo.owner).join(format!("{}.git", repo.name))
    }

    /// Converts a repository that is here, while nobody else uses it. The commits of `known` stay, though no branch has
    /// them any more. The old repository is moved to [`Self::as_it_was`]. If this was done before, but not
    /// [`Self::convert_done`], it is told again.
    pub async fn convert_here(
        &self,
        repo: &Repo,
        known: Vec<String>,
        submodules: HashMap<Old, New>,
    ) -> Result<Converted, GitError> {
        let (path, old) = (self.path(repo), self.as_it_was(repo));
        // It was stopped between the two renames below.
        if !path.exists() && old.exists() {
            std::fs::rename(&old, &path)?;
        }
        let path = self.find(repo)?;
        match std::fs::read_to_string(path.join(NAMES)) {
            Ok(names) => {
                let ids = names.lines().filter_map(|line| line.split_once(' '));
                let ids = ids.map(|(old, new)| (old.to_owned(), new.to_owned())).collect();
                return Ok(Converted { ids, ..Default::default() });
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        let from = path.clone();
        blocking(move || match object_len(&from)? {
            40 => keep(&from, known),
            _ => Err(broken("it uses SHA-256 already")),
        })
        .await?;
        if old.exists() {
            return Err(broken(format!("{} is in the way", old.display())));
        }
        let (new, converted) = self.converted(path.clone(), submodules).await?;
        let names: String = converted.ids.iter().map(|(old, new)| format!("{old} {new}\n")).collect();
        let mut file = std::fs::File::create(new.folder.join(NAMES))?;
        file.write_all(names.as_bytes())?;
        file.sync_all()?;
        self.install_hook(&new.folder)?;
        std::fs::create_dir_all(old.parent().expect("an owner's folder"))?;
        std::fs::rename(&path, &old)?;
        if let Err(error) = std::fs::rename(&new.folder, &path) {
            std::fs::rename(&old, &path)?;
            return Err(error.into());
        }
        Ok(converted)
    }

    /// Whether a conversion ended before [`Self::convert_done`].
    pub fn half_converted(&self, repo: &Repo) -> bool {
        self.path(repo).join(NAMES).exists()
    }

    /// Whether the repository has the log of a work.
    pub async fn has_log(&self, repo: &Repo) -> Result<bool, GitError> {
        // One that was stopped between two renames is as it was, and was asked about then.
        let Ok(path) = self.find(repo) else { return Ok(false) };
        let found =
            crate::git().arg("-C").arg(path).args(["rev-parse", "--verify", "--quiet", LOG_REF]).output().await?;
        Ok(found.status.success())
    }

    /// Everything that named the commits of a converted repository has their new ids.
    pub fn convert_done(&self, repo: &Repo) -> Result<(), GitError> {
        Ok(std::fs::remove_file(self.path(repo).join(NAMES))?)
    }
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, GitError> + Send + 'static,
) -> Result<T, GitError> {
    tokio::task::spawn_blocking(work).await.map_err(|e| GitError::Git(format!("a task failed: {e}")))?
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::scratch;

    fn git(dir: &Path, args: &[&str]) -> String {
        let mut command = std_git();
        command.args(["-c", "user.name=Test", "-c", "user.email=test@example.org", "-c", "gpg.format=ssh"]);
        let output = command.current_dir(dir).args(args).output().unwrap();
        assert!(output.status.success(), "{args:?}: {}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    }

    /// A copy of the repository at `from`, as if it had been fetched.
    fn copy(repositories: &Repositories, from: &Path) -> Fetched {
        let new = repositories.room("fetched").unwrap();
        git(from, &["clone", "-q", "--mirror", from.to_str().unwrap(), new.folder.to_str().unwrap()]);
        new
    }

    /// Git knows the way back: a SHA-256 repository that is told to can name what comes into it by its SHA-1 ids too.
    /// They must be the old ones, for every object.
    fn check(old: &Path, new: &Fetched, converted: &Converted) {
        git(&new.folder, &["fsck", "--strict", "--full"]);
        let back = scratch();
        std::fs::create_dir_all(&back).unwrap();
        git(&back, &["init", "-q", "--bare", "--object-format=sha256"]);
        git(&back, &["config", "core.repositoryFormatVersion", "1"]);
        git(&back, &["config", "extensions.compatObjectFormat", "sha1"]);
        // In the order they build on each other, one by one.
        let mut ids: HashMap<String, String> = HashMap::new();
        for (kind, id) in in_order(&new.folder) {
            let content = std_git().arg("-C").arg(&new.folder).args(["cat-file", &kind, &id]).output().unwrap().stdout;
            let mut write = std_git();
            write.arg("-C").arg(&back).args(["hash-object", "-w", "--stdin", "-t", &kind]);
            let mut child = write.stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
            child.stdin.take().unwrap().write_all(&content).unwrap();
            let written = child.wait_with_output().unwrap();
            assert_eq!(String::from_utf8_lossy(&written.stdout).trim(), id);
            let was = git(&back, &["rev-parse", "--output-object-format=sha1", &id]);
            ids.insert(was, id);
        }
        let before = git(old, &["rev-list", "--all", "--objects", "--no-object-names"]);
        let mut before: Vec<String> = before.lines().map(str::to_owned).collect();
        before.sort();
        let mut after: Vec<String> = ids.keys().cloned().collect();
        after.sort();
        assert_eq!(before, after);
        for (old, new) in &converted.ids {
            assert_eq!(ids.get(old), Some(new));
        }
        let _ = std::fs::remove_dir_all(&back);
    }

    /// The objects of a SHA-256 repository, each after those it names.
    fn in_order(folder: &Path) -> Vec<(String, String)> {
        let all = git(folder, &["rev-list", "--all", "--topo-order", "--reverse", "--objects", "--no-object-names"]);
        let mut found: Vec<(String, String)> =
            all.lines().map(|id| (git(folder, &["cat-file", "-t", id]), id.to_owned())).collect();
        // Trees after those in them, tags of tags after those.
        let depth = |kind: &str, id: &str| match kind {
            "tree" => {
                let inner = git(folder, &["ls-tree", "-r", "-t", "--format=%(objecttype) %(path)", id]);
                let trees = inner.lines().filter_map(|l| l.strip_prefix("tree "));
                trees.map(|path| path.matches('/').count() + 1).max().unwrap_or(0)
            }
            "tag" => usize::from(git(folder, &["cat-file", "tag", id]).contains("\ntype tag\n")),
            _ => 0,
        };
        let order = ["blob", "tree", "commit", "tag"];
        found.sort_by_cached_key(|(kind, id)| (order.iter().position(|k| k == kind), depth(kind, id)));
        found
    }

    #[tokio::test]
    async fn git_finds_the_old_ids_in_what_was_converted() {
        let root = scratch();
        let work = root.join("work");
        std::fs::create_dir_all(&work).unwrap();
        let key = root.join("key");
        let made =
            std::process::Command::new("ssh-keygen").args(["-q", "-t", "ed25519", "-N", "", "-f"]).arg(&key).status();
        assert!(made.unwrap().success());
        let sign = format!("user.signingKey={}", key.display());
        let sign = ["-c", sign.as_str()];
        let git_signed = |args: &[&str]| git(&work, &[&sign, args].concat());
        git(&work, &["init", "-q", "--object-format=sha1", "--initial-branch=trunk"]);
        std::fs::create_dir_all(work.join("a/b/c")).unwrap();
        std::fs::write(work.join("a/b/c/deep.txt"), "deep\n").unwrap();
        std::fs::write(work.join("a.b"), "sorts between\n").unwrap();
        std::fs::write(work.join("empty"), "").unwrap();
        // More than one part of anything, and nothing that compresses well.
        let mut state = 1u32;
        let noise = std::iter::repeat_with(|| {
            state = state.wrapping_mul(1664525).wrapping_add(1013904223);
            (state >> 24) as u8
        });
        std::fs::write(work.join("noise"), noise.take(300_000).collect::<Vec<_>>()).unwrap();
        std::fs::write(work.join("run.sh"), "#!/bin/sh\n").unwrap();
        git(&work, &["add", "."]);
        git(&work, &["update-index", "--chmod=+x", "run.sh"]);
        git(&work, &["commit", "-q", "-m", "One\n\ntree 0000\nparent of nothing\n"]);
        git(&work, &["checkout", "-q", "-b", "side"]);
        std::fs::write(work.join("side"), "side\n").unwrap();
        git(&work, &["add", "."]);
        git_signed(&["commit", "-q", "-S", "-m", "Signed"]);
        git_signed(&["tag", "-s", "v1", "-m", "Signed, too\n\nobject lesson"]);
        git(&work, &["tag", "-a", "of-tag", "-m", "A tag of a tag", "v1"]);
        git(&work, &["tag", "of-tree", "HEAD^{tree}"]);
        git(&work, &["checkout", "-q", "trunk"]);
        git(&work, &["-c", "i18n.commitEncoding=ISO-8859-1", "commit", "-q", "--allow-empty", "-m", "Gr\u{fc}\u{df}e"]);
        git_signed(&["merge", "-q", "--no-ff", "-S", "-m", "Merges a signed tag", "v1"]);
        let head = git(&work, &["cat-file", "commit", "HEAD"]);
        assert!(head.contains("\nmergetag object ") && head.contains("\ngpgsig "), "{head}");
        git(&work, &["update-ref", "refs/pull/7/head", "side"]);

        let repositories = Repositories::open(root.join("data")).unwrap();
        let fetched = copy(&repositories, &work);
        assert!(fetched.is_sha1().await.unwrap());
        let (new, converted) = repositories.convert(fetched, HashMap::new()).await.unwrap();
        assert!(!new.is_sha1().await.unwrap() && converted.submodules.is_empty());
        check(&work, &new, &converted);
        let refs = |dir: &Path| {
            git(
                dir,
                &[
                    "for-each-ref",
                    "--format=%(refname) %(objecttype) %(contents:subject)",
                    "refs/heads",
                    "refs/tags",
                    "refs/pull",
                ],
            )
        };
        assert_eq!(refs(&new.folder), refs(&work));
        assert_eq!(git(&new.folder, &["symbolic-ref", "HEAD"]), "refs/heads/trunk");
        let clone = root.join("clone");
        git(&root, &["clone", "-q", new.folder.to_str().unwrap(), clone.to_str().unwrap()]);
        for file in ["a/b/c/deep.txt", "a.b", "empty", "noise", "run.sh", "side"] {
            assert_eq!(std::fs::read(work.join(file)).unwrap(), std::fs::read(clone.join(file)).unwrap(), "{file}");
        }

        drop(new);

        // A submodule by the new id of its commit, if that is known; else by the old one.
        let sub = git(&work, &["rev-parse", "HEAD"]);
        let lost = "1".repeat(40);
        for (path, commit) in [("known", &sub), ("lost", &lost)] {
            git(&work, &["update-index", "--add", "--cacheinfo", &format!("160000,{commit},{path}")]);
        }
        git(&work, &["commit", "-q", "-m", "Submodules"]);
        let known = &converted.ids.iter().find(|(old, _)| *old == sub).unwrap().1;
        let known = [(id(sub.as_bytes()).unwrap(), id(known.as_bytes()).unwrap())];
        let (new, converted) =
            repositories.convert(copy(&repositories, &work), known.into_iter().collect()).await.unwrap();
        assert_eq!(converted.submodules, std::slice::from_ref(&lost));
        let named = git(&new.folder, &["ls-tree", "--object-only", "trunk", "known", "lost"]);
        assert_eq!(named, format!("{}\n{lost}{}", hex(&known[0].1), "0".repeat(24)));
        drop(new);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// What git itself never writes, but takes: anyone may have it in a pull request, and it must not stop an import.
    #[tokio::test]
    async fn one_that_is_here_is_converted_in_its_place_and_goes_on_where_it_stopped() {
        let root = scratch();
        let repositories = Repositories::open(root.join("repositories")).unwrap();
        let repo = Repo::new("ada", "notes").unwrap();
        let path = repositories.path(&repo);
        std::fs::create_dir_all(&path).unwrap();
        git(&path, &["init", "-q", "--bare", "--object-format=sha1", "-b", "main"]);
        let tree = git(&path, &["mktree"]);
        let made = |message: &str| git(&path, &["commit-tree", &tree, "-m", message]);
        let (kept, lost, log) = (made("Kept"), made("Lost"), made("Log"));
        for (name, id) in [("refs/heads/main", &kept), ("refs/plektaro/log", &log)] {
            git(&path, &["update-ref", name, id]);
        }
        git(&path, &["update-ref", &format!("{MERGED_REFS}{kept}"), &kept]);

        let known = vec![lost.clone(), "0".repeat(40), "main".into()];
        let converted = repositories.convert_here(&repo, known.clone(), HashMap::new()).await.unwrap();
        let ids: HashMap<_, _> = converted.ids.iter().cloned().collect();
        assert_eq!(ids.len(), 2, "not the log: {ids:?}");
        let refs = git(&path, &["for-each-ref", "--format=%(refname) %(objectname)"]);
        let mut expected = [
            format!("refs/heads/main {}", ids[&kept]),
            format!("{MERGED_REFS}{0} {0}", ids[&kept]),
            format!("{MERGED_REFS}{0} {0}", ids[&lost]),
        ];
        expected.sort();
        assert_eq!(refs, expected.join("\n"));

        // Nobody said it was done: the same again.
        assert!(repositories.half_converted(&repo));
        let again = repositories.convert_here(&repo, known.clone(), HashMap::new()).await.unwrap();
        assert_eq!(again.ids, converted.ids);
        repositories.convert_done(&repo).unwrap();
        let error = repositories.convert_here(&repo, known.clone(), HashMap::new()).await.unwrap_err();
        assert!(error.to_string().contains("SHA-256 already"), "{error}");

        // Stopped after the old one was moved away: nothing is lost.
        std::fs::rename(&path, root.join("new")).unwrap();
        let once_more = repositories.convert_here(&repo, known, HashMap::new()).await.unwrap();
        assert_eq!(once_more.ids, converted.ids);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn odd_objects_are_no_obstacle() {
        let (tree, parent) = ([1; 20], [2; 20]);
        let done = HashMap::from([(tree, [3; 32]), (parent, [4; 32])]);
        let ids = Ids { done, elsewhere: &HashMap::new(), unknown: Default::default() };
        let (old_tree, new_tree) = ("01".repeat(20), "03".repeat(32));
        let lost = "ab".repeat(20);
        let rest = format!(
            "author A <a@example.org> 1 +0000\ncommitter A <a@example.org> 1 +0000\ntree {lost}\nparent {lost}\n\
             mergetag object {lost}\n type commit\n tag gone\n\nWhy\n"
        );
        let old = format!("tree {old_tree}\nparent {}\n{rest}", "02".repeat(20));
        let (new, whole) = commit(old.as_bytes(), &ids).unwrap();
        assert_eq!(String::from_utf8(new).unwrap(), format!("tree {new_tree}\nparent {}\n{rest}", "04".repeat(32)));
        assert!(!whole);
        assert_eq!(ids.of_text("aB".repeat(20).as_bytes()).unwrap_err().to_string().matches(&lost).count(), 1);

        let mut content = Vec::new();
        for mode in ["40000", "040000", "40755", "160000", "160755", "100644", "120000"] {
            content.extend(format!("{mode} x\0").into_bytes());
            content.extend(tree);
        }
        let kinds: Vec<_> = entries(&content).unwrap().iter().map(|e| (e.is_tree(), e.is_submodule())).collect();
        let (tree, submodule, file) = ((true, false), (false, true), (false, false));
        assert_eq!(kinds, [tree, tree, tree, submodule, submodule, file, file]);
    }

    /// Real repositories: `PLEKTARO_TEST_SHA1_REPOS` names their folders, with `:` between them; otherwise skipped.
    #[tokio::test]
    async fn real_repositories() {
        let Ok(folders) = std::env::var("PLEKTARO_TEST_SHA1_REPOS") else {
            eprintln!("skipped: PLEKTARO_TEST_SHA1_REPOS is not set");
            return;
        };
        for folder in folders.split(':').map(Path::new) {
            let root = scratch();
            let repositories = Repositories::open(root.join("data")).unwrap();
            let fetched = copy(&repositories, folder);
            let start = std::time::Instant::now();
            let old = reachable(&fetched.folder).unwrap().len();
            let kept = root.join("kept");
            git(&root, &["clone", "-q", "--mirror", fetched.folder.to_str().unwrap(), kept.to_str().unwrap()]);
            let (new, converted) = repositories.convert(fetched, HashMap::new()).await.unwrap();
            eprintln!("{}: {old} objects in {:?}", folder.display(), start.elapsed());
            check(&kept, &new, &converted);
            let _ = std::fs::remove_dir_all(&root);
        }
    }
}
