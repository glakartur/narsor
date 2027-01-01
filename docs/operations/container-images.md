# Container images

Every release publishes the images that a Kubernetes installation needs.
This page describes the images, how to check and mirror them, how to build
your own, and the contract a task image must meet. The installation steps
are in [Install on Kubernetes](../install/kubernetes.md).

## The release images

Every release publishes the images a Kubernetes installation needs to GitHub
Container Registry, as `ghcr.io/OWNER/narsor-<component>` (`OWNER` is the
GitHub owner of the Narsor repository, in lower case), tagged with the
version and attested with build provenance. Narsor on Kubernetes refers to
images by digest only, so the release also has an asset `images.json`:

```json
{
  "schema": 1,
  "version": "1.4.0",
  "images": {
    "server":     "ghcr.io/OWNER/narsor-server@sha256:…",
    "controller": "ghcr.io/OWNER/narsor-controller@sha256:…",
    "runtime":    "ghcr.io/OWNER/narsor-runtime@sha256:…",
    "task-base":  "ghcr.io/OWNER/narsor-task-base@sha256:…",
    "gateway":    "ghcr.io/OWNER/narsor-gateway@sha256:…",
    "egress-init":   "ghcr.io/OWNER/narsor-egress-init@sha256:…",
    "egress-filter": "ghcr.io/OWNER/narsor-egress-filter@sha256:…"
  }
}
```

| Image | Holds | Runs as |
| --- | --- | --- |
| `narsor-server` | `narsor-server`, `narsor-observer-worker`, `narsor-cli` on `PATH`, `git` and `ssh` for catalog sets, and `curl` and `jq` for automation scripts when the server runs the [observer worker](observer-worker.md#where-the-worker-runs) itself | 65532 |
| `narsor-controller` | `narsor-controller`, a CA bundle and `ssh-keyscan` (records the SSH host keys of task clones) | 65532 |
| `narsor-runtime` | the runtime bundle: statically linked `narsor-runner`, `narsor-observer-worker` and `narsor-cli` at `/narsor/bin/` (see [The runtime bundle image](#the-runtime-bundle-image)) | the task Pod's user |
| `narsor-task-base` | optional: a minimal base for your task image (`/bin/sh`, `git`, `ssh`, a CA bundle, user 1000 with a home). No chart and no Narsor program uses it. | 1000 |
| `narsor-gateway` | `narsor-gateway` and a CA bundle, nothing else | 65532 |
| `narsor-egress-init` | `narsor-egress-filter` (static) and `nftables`. The init container of a task Pod: sets the egress rules, then ends. See [The task egress filter](task-egress.md). | root, with `NET_ADMIN` |
| `narsor-egress-filter` | `narsor-egress-filter` (static) and a CA bundle. The sidecar of a task Pod. | 65532 |

**Visibility.** GHCR makes a new package private. The owner of the
repository makes the seven `narsor-*` packages public once; otherwise every
cluster needs an `imagePullSecret` with read access to them (a mirror, below,
avoids that).

**No image contains a harness.** Narsor does not depend on Claude Code,
Codex or any other harness. Put the harness your tasks use in your own task
image, as a component of `runtime-runner` (see
[The runtime definitions](../user/local-docker.md#the-runtime-definitions)).

## Check, mirror or build

**Check the provenance** of an image before you use it:

```bash
gh attestation verify oci://ghcr.io/OWNER/narsor-server@sha256:… --repo OWNER/narsor
```

**Mirror to your own registry.** A mirror must keep the digests, because
`images.json` and the catalogue name images by digest:

```bash
skopeo copy --all --preserve-digests \
  docker://ghcr.io/OWNER/narsor-server@sha256:… \
  docker://registry.example.com/narsor/narsor-server:1.4.0
# or: crane copy ghcr.io/OWNER/narsor-server@sha256:… registry.example.com/narsor/narsor-server:1.4.0
```

Then write your own `images.json` with the mirror's names and the same
digests. The images of the two runtimes (tasks and automation scripts) are not
release images: the owner of an instance builds them and pushes them to a registry that the cluster can pull from. When your cluster's admission policy allows images only from
certain registries, add the mirror there; Narsor itself has no registry
allowlist.

**Build your own.** The images copy release binaries; nothing is compiled.
From a checkout of the release's tag, with the two release archives
(`narsor-linux-x86_64-gnu.tar.gz`, `narsor-runtime-linux-x86_64-musl.tar.gz`)
and their `.sha256` files in one directory:

```bash
dist/images/build.sh <release-dir> registry.example.com/narsor 1.4.0 --push \
  | dist/images/images-json.sh 1.4.0 > images.json
dist/images/build.sh <release-dir> narsor-test dev | dist/images/test-images.sh   # local check, no push
```

`build.sh` verifies the archives' checksums and prints one
`<component> <reference>` line per image. The base images are pinned by
digest in `dist/images/Dockerfile`; change them there if your organisation
requires its own.

## The runtime bundle image

The bundle image (`runtime` in `images.json`) carries the Narsor programs
that run in a task environment under `/narsor`: `narsor-runner`,
`narsor-observer-worker` and `narsor-cli`. The init container runs
`cp -a /narsor/. /opt/narsor/` as `run_as_user` of the controller's
`backend.yaml`, so the image needs `cp` and the payload must be
self-contained (statically linked or carrying its own loader and libraries).
The tool images that an older task pins are copied the same way under
`/opt/narsor-tools`.

The Kubernetes controller takes the bundle from `NARSOR_RUNTIME_BUNDLE` (or
`--runtime-bundle`), else from `runtime_bundle` of `backend.yaml`. The
instance chart sets `NARSOR_RUNTIME_BUNDLE` from `images.runtime` at every
install and upgrade, so the bundle always belongs to the Narsor version of
the instance (see [The instance chart](instance-chart.md#upgrade-by-hand)).
The user never sets it. A local controller mounts the runner of its host
instead.

The published bundle (`narsor-runtime`) holds **statically linked** Narsor
binaries (musl) and no harness. Because they bring no libc dependency, any
task base image that meets the contract below works, whether it uses glibc
of any version or musl (Alpine). A harness (Claude Code, Codex, …) is not
part of any Narsor image; bring it in your task image.

## The task base image

The main container runs the approved image of `runtime-runner` (see [The runtime images](../user/task-image.md)) with its command replaced
by `/opt/narsor/bin/narsor-runner`. The runner checks the contract before any
work and reports a readable `base_image_contract` problem otherwise:

* supported platform and architecture, `/bin/sh` and basic tools;
* `git` and a CA bundle (`/etc/ssl/certs/ca-certificates.crt` or equivalent);
  `ssh` too when a task clones a repository over SSH (see
  [Git access](../user/catalogue.md#git-access));
* runs as **non-root** — by default uid/gid 1000 (`run_as_user`,
  `run_as_group`, `fs_group`). The task image must be built for
  `run_as_user:run_as_group`: a build takes the user from the controller,
  and a controller refuses an image built for another user;
* `/etc/passwd` has an entry for the task uid and `/etc/group` one for its
  gid (a build with components adds them; a ready image must have them);
* a writable mounted `$HOME` (the runner always sets a private HOME on task
  storage);
* the start command can be overridden.

Task start never installs packages and never logs in interactively.

**Fixed `PATH`.** Kubernetes cannot append to an image's own `PATH`, so the
main container's `PATH` is spelled out: the runtime bundle and tool
directories first, then
`/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin`. Tools an image
installs elsewhere (e.g. `/opt/conda/bin`) are not on `PATH` unless the
workflow uses absolute paths.

One task runs in one container on one image. A workflow state cannot set
its own `image`: such a workflow does not pass validation.
