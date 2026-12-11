# K8s platform, plan A: published images — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Every Narsor release publishes the container images a Kubernetes
installation needs, by digest, on GitHub Container Registry, plus an
`images.json` that names them; an organisation can mirror them or build its
own from the same Dockerfile.

**Architecture:** The release already builds one glibc archive. We add a
statically linked (musl) `narsor-runner` archive, one multi-target
production Dockerfile that only copies release binaries into small base
images, a script that writes `images.json` from pushed digests, a release
job that builds, pushes, attests and verifies the images, and a CI job that
builds and tests the images without pushing.

**Tech Stack:** Bash, Docker/Buildx, GitHub Actions, Rust target
`x86_64-unknown-linux-musl`.

**Spec:** `docs/brainstorms/2026-12-08-k8s-multi-user-platform-requirements.md`
(section "Part 0 — images", decisions "No harness in release artifacts" and
"The controller never runs a harness"). This is plan A of six (A images,
B internal listener + charts, C `narsor-admin` + bootstrap enrollment,
D `auth login`, E harness profile edit + harness as tool image, F gateway +
sleep). The gateway image is added in plan F.

## Global Constraints

- Everything in English (AGENTS.md); commit format
  `<gitmoji> [NARSOR] <type>(<scope>): <summary>`; commit steps run only
  when Artur has asked for commits in this execution, otherwise stage only.
- No image contains a harness (Claude Code, Codex, …).
- The controller image holds only `narsor-controller` and a CA bundle.
- Images are referenced by digest (`name@sha256:<64 hex>`); `images.json`
  carries only digest references.
- Images run as non-root: server and controller uid/gid 65532, task base
  uid/gid 1000 (backend default `run_as_user`).
- Image names: `ghcr.io/<owner lower-case>/narsor-<component>`, components
  `server`, `controller`, `runtime`, `task-base`.
- Release tag format stays `vMAJOR.MINOR.PATCH`; images are tagged with the
  version without `v` as well as pushed by digest.
- Every third-party image (`debian`, `busybox`) and every GitHub Action is
  pinned by digest / commit SHA, as the existing workflows do.
- The runtime bundle contract (`docs/operations/remote-backends.md` §8):
  `/narsor/bin/narsor-runner` in the image, `cp` available, payload
  self-contained.

## Review Focus

1. A task base image without glibc (Alpine) — the bundled runner must still
   start. Pinned by the `alpine` case in Task 1's test.
2. A task base image with an old glibc (Ubuntu 22.04, glibc 2.35) — the
   runner must start. Pinned by the `ubuntu:22.04` case in Task 1's test.
3. A re-run of the release workflow for the same tag — `images.json` must
   name exactly the digests now in the registry. Pinned by the
   pull-and-compare step in Task 4.
4. A repository owner with upper-case letters (forks) — GHCR names must be
   lower-case. Pinned by Task 3's test.
5. An automation script in the server Pod that calls `curl`, `jq` or
   `narsor-cli` — they must be on `PATH`. Pinned by Task 2's image test.

---

### Task 1: Statically linked runner archive

**Files:**
- Modify: `dist/package-linux.sh`
- Create: `dist/test-runner-static.sh`
- Modify: `.github/workflows/ci.yml`, `.github/workflows/release.yml`
  (install the musl target and `musl-tools`, run the test script, list the
  new asset in the upload and verify steps)

**Interfaces:**
- Produces: `dist/release/narsor-runner-linux-x86_64-musl.tar.gz` (+
  `.sha256`) holding `narsor-runner` (static, no `PT_INTERP`) and
  `manifest.json` `{"target": "x86_64-unknown-linux-musl", "version":
  "<version>", "binaries": ["narsor-runner"]}`; Task 2 consumes it.

- [ ] **Step 1: Prove the build works** — run
  `rustup target add x86_64-unknown-linux-musl && cargo build --release --locked -p narsor-runner --target x86_64-unknown-linux-musl`.
  Expected: success. If `aws-lc-sys` or `zstd-sys` fail, install
  `musl-tools` and `cmake` (`CC_x86_64_unknown_linux_musl=musl-gcc`);
  if it still fails, stop and report to Artur — do not switch TLS
  backends inside this plan.

- [ ] **Step 2: Write the failing test** `dist/test-runner-static.sh
  <archive>`: unpacks the archive, fails unless `readelf -l narsor-runner`
  shows no `INTERP` header, then for each image in `alpine:3.21`,
  `ubuntu:22.04`, `debian:trixie-slim` (pinned by digest) runs
  `docker run --rm -v <dir>:/narsor:ro <image> /narsor/narsor-runner --version`
  and fails unless the output is `narsor-runner <manifest version>`.

- [ ] **Step 3: Run it** — `bash dist/test-runner-static.sh dist/release/narsor-runner-linux-x86_64-musl.tar.gz`.
  Expected: FAIL, archive missing.

- [ ] **Step 4: Extend `dist/package-linux.sh`**: after the glibc build,
  `cargo build -p narsor-runner --release --locked --target x86_64-unknown-linux-musl`,
  check with `readelf -l` that it has no `INTERP` and that `--version`
  matches `$version`, and write the second archive and checksum with the
  same temp-file-then-`mv` pattern the script uses for the first.

- [ ] **Step 5: Run the test again.** Expected: PASS for all three images.

- [ ] **Step 6: Wire the workflows** — both `verify` jobs install the target
  and `musl-tools`, run `dist/test-runner-static.sh`; `release.yml` uploads,
  attests and verifies the new archive next to the existing one.

- [ ] **Step 7: Commit** — `📦 [NARSOR] build(dist): statically linked runner archive`.

### Task 2: Production Dockerfile

**Files:**
- Create: `dist/images/Dockerfile`
- Create: `dist/images/build.sh`
- Create: `dist/images/test-images.sh`

**Interfaces:**
- Consumes: the two release archives (Task 1).
- Produces: `dist/images/build.sh <release-dir> <registry-prefix> <tag>
  [--push]` builds the four targets as `<registry-prefix>/narsor-<component>:<tag>`,
  and with `--push` pushes them and prints one line per image:
  `<component> <name>@sha256:<64 hex>`. Without `--push` it loads the
  images locally and prints `<component> <name>:<tag>`. Tasks 3–5 consume
  this output format.

Targets of `dist/images/Dockerfile` (build context: a staging directory
`build.sh` makes with `glibc/` and `musl/` from the archives):

| Target | Base | Content | User |
| --- | --- | --- | --- |
| `server` | `debian:trixie-slim` | `ca-certificates curl jq git`; `narsor-server narsor-observer-worker narsor-cli` in `/opt/narsor/bin`, which is on `PATH` | 65532 |
| `controller` | `debian:trixie-slim` | `ca-certificates`; `narsor-controller` in `/opt/narsor/bin` | 65532 |
| `runtime` | `busybox` | static `narsor-runner` at `/narsor/bin/narsor-runner` | 65532 |
| `task-base` | `debian:trixie-slim` | `ca-certificates git`; user `narsor` uid/gid 1000 with a home | 1000 |

- [ ] **Step 1: Write the failing test** `dist/test-images.sh` (expects
  `build.sh` output without `--push` on stdin) asserting, by `docker run`:
  server — `narsor-server --version`, `narsor-cli --version`,
  `command -v curl jq git`, `id -u` = 65532; controller —
  `narsor-controller --version`, `id -u` = 65532, `ls /opt/narsor/bin` is
  exactly `narsor-controller`; runtime — `cp -a /narsor/. /tmp/x` succeeds
  and `/tmp/x/bin/narsor-runner --version` works; task-base — `git
  --version`, `id -u` = 1000, `/etc/ssl/certs/ca-certificates.crt` exists;
  every image — `command -v claude codex` finds nothing.

- [ ] **Step 2: Run it** against `bash dist/package-linux.sh` output.
  Expected: FAIL, `build.sh` missing.

- [ ] **Step 3: Write `Dockerfile` and `build.sh`** per the table above.
  `build.sh` verifies both archives against their `.sha256` before use.

- [ ] **Step 4: Run** `bash dist/images/build.sh dist/release narsor-test dev | bash dist/images/test-images.sh`.
  Expected: PASS.

- [ ] **Step 5: Commit** — `🐳 [NARSOR] build(images): production Dockerfile and image tests`.

### Task 3: `images.json`

**Files:**
- Create: `dist/images/images-json.sh`
- Create: `dist/images/test-images-json.sh`

**Interfaces:**
- Consumes: `build.sh --push` output on stdin; arguments `<version>`.
- Produces: `images.json`, the contract plan C reads:

```json
{
  "schema": 1,
  "version": "1.4.0",
  "images": {
    "server":     "ghcr.io/glakartur/narsor-server@sha256:…",
    "controller": "ghcr.io/glakartur/narsor-controller@sha256:…",
    "runtime":    "ghcr.io/glakartur/narsor-runtime@sha256:…",
    "task-base":  "ghcr.io/glakartur/narsor-task-base@sha256:…"
  }
}
```

- [ ] **Step 1: Write the failing test** feeding fixed lines and asserting
  (with `jq`): exactly the four keys; every value matches
  `^[a-z0-9./-]+@sha256:[0-9a-f]{64}$`; `version` equals the argument;
  input with a missing component, a tag instead of a digest, or a name with
  upper-case letters (`ghcr.io/GlakArtur/…`) exits non-zero with a message
  naming the problem.

- [ ] **Step 2: Run it.** Expected: FAIL, script missing.

- [ ] **Step 3: Implement `images-json.sh <version>`** with `jq -n`.

- [ ] **Step 4: Run it.** Expected: PASS.

- [ ] **Step 5: Commit** — `✨ [NARSOR] feat(images): images.json release manifest`.

### Task 4: Release job publishes images

**Files:**
- Modify: `.github/workflows/release.yml`

**Interfaces:**
- Consumes: Tasks 1–3.
- Produces: release asset `images.json`; GHCR packages
  `narsor-{server,controller,runtime,task-base}`, tag `<version>`, each
  with build provenance attestation.

- [ ] **Step 1: Add job `images`** (`needs: verify`, `permissions:
  contents: read, packages: write, attestations: write, id-token: write`):
  download `linux-release`, log in to `ghcr.io` with `GITHUB_TOKEN`,
  prefix `ghcr.io/${GITHUB_REPOSITORY_OWNER,,}`, run `build.sh --push`,
  run `images-json.sh`, attest each image with
  `actions/attest-build-provenance` (`subject-name`, `subject-digest`,
  `push-to-registry: true`), upload `images.json` as artifact.

- [ ] **Step 2: Make `publish` need `images`** and upload `images.json`
  with the other assets; add it to the "Verify published assets" list.

- [ ] **Step 3: Add the verification** in `publish`: for every value of
  `images.json`, `docker buildx imagetools inspect <ref>` succeeds and
  `gh attestation verify oci://<ref> --repo "$GITHUB_REPOSITORY"` passes.

- [ ] **Step 4: Check the workflow** — `actionlint .github/workflows/release.yml`
  (or the GitHub UI's validation if `actionlint` is unavailable).
  Expected: no errors. A real run happens only at the next release; say so
  in the report.

- [ ] **Step 5: Commit** — `👷 [NARSOR] ci(release): publish images and images.json`.

### Task 5: CI builds and tests the images

**Files:**
- Modify: `.github/workflows/ci.yml`

- [ ] **Step 1: Add a step after the archive build**:
  `bash dist/images/build.sh dist/release narsor-ci ci | bash dist/images/test-images.sh`
  and `bash dist/images/test-images-json.sh`.

- [ ] **Step 2: Check** with `actionlint`. Expected: no errors.

- [ ] **Step 3: Commit** — `👷 [NARSOR] ci: build and test images on every change`.

### Task 6: Documentation

**Files:**
- Modify: `docs/operations/remote-backends.md` (§3 runtime catalogue
  example, §5 `controller.yaml` image, §8 image contracts)
- Modify: `docs/operations/installation.md` (a "Container images" section)
- Modify: `deploy/kubernetes/controller.yaml` (comment pointing at
  `images.json`)

- [ ] **Step 1: Write the "Container images" section**: the four images
  and what each holds; where `images.json` is; that no image contains a
  harness and how a harness reaches a task (tool image, plan E — mark as
  coming); how to mirror with digests preserved
  (`skopeo copy --all --preserve-digests` or `crane copy`) and why a
  mirror must keep digests; how to build from `dist/images/Dockerfile`
  with `build.sh` against one's own registry; how to verify provenance
  (`gh attestation verify oci://…`).

- [ ] **Step 2: Update §8**: the runtime bundle's runner is statically
  linked, so any base image with `/bin/sh`, `git` and a CA bundle works,
  whatever its libc; replace the `ghcr.io/narsor/…` placeholders with the
  real naming scheme.

- [ ] **Step 3: Run** `cargo test --workspace` (AGENTS.md: before
  reporting done; docs tests and fixtures may reference these files).
  Expected: PASS.

- [ ] **Step 4: Commit** — `📝 [NARSOR] docs(images): published images, mirroring and own builds`.
