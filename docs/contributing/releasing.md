<!-- SPDX-License-Identifier: Apache-2.0 -->
<!-- SPDX-FileCopyrightText: 2026 Alexander Mohr -->

# Releasing

This page is for maintainers. It covers how releases are numbered, how to publish one, and how to take a bad one back.

## Version numbers

A release is a Git tag `vX.Y.0` on a commit of `main`, numbered by [SemVer](https://semver.org/). While Assimilate is in alpha the major version stays 0, and every release raises the minor version: `v0.2.0`, `v0.3.0`, and so on. A `v0.x` release may contain breaking changes; its changelog lists them first.

The last number of a release is always 0, because the builds of `main` use it. CI numbers them with the major and minor version in the crate's `Cargo.toml` and the count of commits since that version was set, so the builds after `v0.2.0` are `0.2.1`, `0.2.2` and up. That keeps each release newer than the nightlies before it and older than the ones after it, which package managers and the Windows installer rely on. A fix for a release is therefore the next minor version.

The first release is `v0.2.0`: the nightlies before it are already numbered `0.1.x`.

## What a release contains

Pushing the tag starts `.github/workflows/release.yml`. It publishes the same files as the Nightly prerelease:

| Where | What |
|---|---|
| GitHub release `vX.Y.0` | Desktop installers, the desktop app's `PKGBUILD` for Arch Linux, Flatpak and Dockerfile, `.deb` and `.rpm` packages of the server and the agent, Linux agent binaries, Windows agent zip, macOS agent tarballs, `SHA256SUMS`, build provenance, and the changelog section as release notes |
| `ghcr.io/alexmohr/assimilate`, `assimilate-agent` and `assimilate-demo` | Tags `X.Y.0`, `X.Y` and `latest`, and from 1.0 on also `X` |

The workflow stops before it builds anything unless the tag has the form above, its commit is on `main`, every version file in the commit carries the same version, `CHANGELOG.md` has a section for it, and the [release key](#before-the-first-release) is configured. The images are published only after every build has passed, and the GitHub release last. Running the workflow of an older release again leaves `latest` where it is. The `nightly` images and the Nightly prerelease are never touched.

## Before the first release

Agents only accept updates signed with the project's [release key](../host-policy.md#signed-agent-updates), and only agents built while the key was configured know it. The release workflow stops before it builds anything if one of the two secrets below is missing. The nightly build only shows a warning and leaves its agents unsigned, so hosts that run it keep needing an SSH login for every upgrade. If the Nightly prerelease has no `.minisig` files, the key is not configured:

1. Install the signing tool and create a key pair. `-E` selects Ed25519 and `-W` leaves the key without a password, as the workflow expects:

    ```bash
    cargo install rsign2 --version 0.7.0 --locked
    rsign generate -E -W -p agent-signing.pub -s agent-signing.key
    ```

2. In the repository settings, under **Secrets and variables → Actions**, add the secret `AGENT_SIGNING_KEY` with the whole content of `agent-signing.key`.
3. Add the secret `AGENT_SIGNING_PUBLIC_KEY` with only the second line of `agent-signing.pub`, the one that starts with `RW`.
4. Store `agent-signing.key` offline and delete it from the computer. Hosts that know this key accept no other, so a lost key means deploying every agent over SSH again.
5. After the next push to `main`, check that the Nightly prerelease has `.minisig` files, one for each Linux agent and one for the Windows package.

Also consider a tag ruleset (**Settings → Rules → Rulesets**) that lets only maintainers create, move or delete tags matching `v*`: whoever can push such a tag can publish a release.

## Publish a release

Replace `0.2.0` with the new version in every step.

1. Start from a current `main` with its full history:

    ```bash
    git fetch origin main --tags --force
    git switch -c release-0.2.0 origin/main
    ```

2. Write the version and the changelog:

    ```bash
    node .github/scripts/release.js prepare 0.2.0
    ```

    The script sets the version in the `Cargo.toml` files, `frontend/package.json` and the lock files. It adds a section to `CHANGELOG.md` from the titles of the `feat`, `fix` and `perf` commits, and of all commits marked `!`, since the last release tag. Scopes that no release contains, such as `ci` or `website`, are left out. The first release lists only features.

3. Edit the new section of `CHANGELOG.md`. It becomes the release notes word for word, so merge or drop entries that say nothing to a user. The script prints the commits it could not sort because their title is not a conventional commit; add the ones that matter.
4. Open a pull request with one commit titled `chore(release): v0.2.0`, and merge it. If another change a user would notice reaches `main` first, add it to the section, or start over from step 1. A change that is in the release but not in its section is missing from the next one too.
5. Wait until the CI run of that commit on `main` is green, including the Nightly jobs. A newer push to `main` can cancel that run; a green run of a later commit does as well. The release workflow builds everything again but does not repeat the tests.
6. Tag the release commit, not whatever `main` points to by now:

    ```bash
    git fetch origin main
    commit=$(git log origin/main -1 --format=%H --grep='^chore(release): v0\.2\.0')
    git show --stat "$commit"
    git switch --detach "$commit"
    node .github/scripts/release.js check v0.2.0
    git tag v0.2.0 "$commit"
    git push origin v0.2.0
    ```

    Pushing the tag is what publishes. Do not create the release on the GitHub website: it would be public before its files exist.

7. Follow the **Release** run under **Actions**. When a job fails, use **Re-run failed jobs**; more than a day later use **Re-run all jobs**, because the agent builds are kept for one day only.
8. Check the result:

    ```bash
    mkdir release-0.2.0 && cd release-0.2.0
    gh release download v0.2.0 --repo alexmohr/assimilate
    sha256sum -c SHA256SUMS
    gh attestation verify assimilate-agent-0.2.0-linux-x86_64 --repo alexmohr/assimilate
    docker buildx imagetools inspect ghcr.io/alexmohr/assimilate:latest
    docker buildx imagetools inspect ghcr.io/alexmohr/assimilate:0.2.0
    ```

    The two images show the same digest. Then follow [Getting Started](../getting-started.md#using-pre-built-docker-images) once with the published images.

Servers and agents do not look for new versions on GitHub. An administrator pulls the new server image, and the server then offers the agent it ships to its hosts. The desktop app has no updater either: users install the new version over the old one.

A host that runs a nightly built from a later commit than the release refuses to update itself to it, because that would be a downgrade. It follows again with the next release.

## Take back a release

Never move a published tag or publish a version twice: servers and hosts may already run it. Withdraw the version, fix the problem on `main`, and publish the next minor version.

### The workflow failed and no image was published

Delete the tag, fix the problem on `main` through a pull request, and tag the fixed commit. The version was never public, so it can be used again:

```bash
git push origin :refs/tags/v0.2.0
git tag -d v0.2.0
```

If the workflow got as far as a draft release, delete that as well with `gh release delete v0.2.0 --repo alexmohr/assimilate`.

### A published release is bad

This example takes back `v0.3.0` and makes `v0.2.0` the latest release again. Keep the tag `v0.3.0`: the next changelog starts from it.

1. Point `latest` back at the previous release in all three image repositories. Log in with a token that has the `write:packages` scope first:

    ```bash
    docker login ghcr.io
    for image in assimilate assimilate-agent assimilate-demo; do
      docker buildx imagetools create \
        -t "ghcr.io/alexmohr/$image:latest" "ghcr.io/alexmohr/$image:0.2.0"
    done
    ```

2. Mark the previous release as the latest, and the bad one as a prerelease:

    ```bash
    gh release edit v0.3.0 --repo alexmohr/assimilate --prerelease
    gh release edit v0.2.0 --repo alexmohr/assimilate --latest
    ```

3. Edit the notes of the bad release: say at the top what is wrong and which version to use instead.
4. If nobody may install it any more, for example because it leaks a secret or destroys data, delete its files with `gh release delete v0.3.0 --repo alexmohr/assimilate`, without `--cleanup-tag`, and its image versions on the package pages on GitHub.
5. Publish the fix as the next minor version.

For the first release there is no earlier one. Skip steps 1 and 2 and delete the image versions tagged `latest` on the package pages instead; `nightly` keeps working.

!!! warning "Servers that already run the bad version"
    A server does not start on a database that a newer version has already migrated. Going back to the previous version needs the database backup from before the update. Say so in the release notes when the bad version contains a migration.

## Related pages

- [Development](development.md): CI and the nightly builds
- [Host Policy](../host-policy.md#signed-agent-updates): how hosts check signed agent builds
- [Agent Management](../agents.md#upgrading-every-agent-at-once): upgrading agents from the server
