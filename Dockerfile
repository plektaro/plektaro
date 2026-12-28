# SPDX-License-Identifier: AGPL-3.0-or-later
# The image of a server: `plektaro serve`, with the web app in it and the git it needs. CI builds it for each
# architecture on a machine of its own. How to run it: deploy/compose.yaml, docs/server.md.

# git, from its source: plektaro needs 2.55 (GIT_MIN in crates/plektaro-git), Debian trixie has 2.47. Without Perl,
# Python and translations, which the server does not use; with curl, for importing from another server over HTTPS.
FROM docker.io/library/debian:trixie-slim@sha256:faa19aad47c2bab02ff384beff2e98af8a452d6a089015a639b502e123d48979 AS git
ARG GIT_VERSION=2.56.1
ARG GIT_SHA256=f0b0bf89264b9bd2e1c640363e7529643989da76281600473c50745cd34a607f
RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates curl gcc libc6-dev libcurl4-openssl-dev libssl-dev make xz-utils zlib1g-dev
WORKDIR /git
RUN curl -fsSLo git.tar.xz "https://www.kernel.org/pub/software/scm/git/git-$GIT_VERSION.tar.xz" \
    && echo "$GIT_SHA256  git.tar.xz" | sha256sum -c - \
    && tar -xJf git.tar.xz --strip-components=1 && rm git.tar.xz
RUN set -- prefix=/usr/local NO_PERL=1 NO_PYTHON=1 NO_TCLTK=1 NO_GETTEXT=1 NO_EXPAT=1 NO_RUST=1 \
        INSTALL_SYMLINKS=1 CFLAGS="-O2" \
    && make -s -j"$(nproc)" "$@" all && make -s "$@" DESTDIR=/out install && strip /out/usr/local/bin/git

# plektaro-core as WebAssembly, which the web app bundles.
FROM docker.io/library/rust:1.99.1-slim-trixie@sha256:f6c4a35d21dbb3c89d7a8d056c193e94fc09037f2b58dd858b09c39a47dd02d7 AS rust
RUN rustup target add wasm32-unknown-unknown \
    && apt-get update && apt-get install -y --no-install-recommends cmake g++ make && rm -rf /var/lib/apt/lists/*
WORKDIR /src
COPY . .
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    sh web/scripts/wasm.sh

# The web app. Install scripts of dependencies do not run.
FROM docker.io/library/node:26.11.1-trixie-slim@sha256:193fe51b64e77981119c98c2002c9e32a70e2f006fb4d25068ce0558998917f0 AS web
RUN npm install --global --ignore-scripts --no-audit --no-fund pnpm@12.13.0
WORKDIR /src/web
COPY web/package.json web/pnpm-lock.yaml web/pnpm-workspace.yaml ./
RUN pnpm install --frozen-lockfile
COPY api /src/api
COPY web/ ./
COPY --from=rust /src/web/src/lib/plektaro.wasm src/lib/plektaro.wasm
RUN pnpm build

FROM rust AS build
COPY --from=web /src/crates/plektaro-api/web crates/plektaro-api/web
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --release --locked -p plektaro && cp target/release/plektaro /plektaro
# Where the server keeps everything, and its backups: a new volume takes the owner of the folder it is mounted on.
RUN mkdir /data /backups

# With a shell, which git runs the hooks of a push with.
FROM docker.io/library/debian:trixie-slim@sha256:faa19aad47c2bab02ff384beff2e98af8a452d6a089015a639b502e123d48979
LABEL org.opencontainers.image.title="plektaro" \
      org.opencontainers.image.description="Branches, merges and signed approvals for any kind of work – the server" \
      org.opencontainers.image.source="https://github.com/plektaro/plektaro" \
      org.opencontainers.image.licenses="AGPL-3.0-or-later"
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates libcurl4t64 zlib1g \
    && rm -rf /var/lib/apt/lists/*
COPY --from=git /out/usr/local /usr/local
COPY --from=git /git/COPYING /usr/share/doc/git/copyright
COPY --from=build /plektaro /usr/local/bin/plektaro
# The licences of what others made and is in the program and the web app; Debian's packages bring their own.
COPY LICENSE crates/plektaro/licenses.txt /usr/share/doc/plektaro/
COPY web/public/licenses.txt /usr/share/doc/plektaro/web-app-licenses.txt
COPY --from=build --chown=65532:65532 --chmod=700 /data /data
COPY --from=build --chown=65532:65532 --chmod=700 /backups /backups
# The default of `--data`, so that `plektaro account list` in the container finds the server's folder.
RUN ln -s data /plektaro-data
USER 65532:65532
ENV HOME=/tmp
WORKDIR /
VOLUME /data /backups
EXPOSE 18100
ENTRYPOINT ["/usr/local/bin/plektaro"]
CMD ["serve", "--host", "0.0.0.0", "--data", "/data"]
