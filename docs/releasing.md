# Releasing Marslight

- [In short](#in-short)
- [Prepare a version](#prepare-a-version)
- [Merge it](#merge-it)
- [Review and publish](#review-and-publish)
- [When something fails](#when-something-fails)
- [Take back a bad release](#take-back-a-bad-release)
- [The signing key](#the-signing-key)
- [Releases of a fork](#releases-of-a-fork)

## In short

1. On GitHub, open **Actions → Prepare release → Run workflow** and choose
   which number to raise.
2. Follow the link in the summary of that run, create the pull request and
   merge it when its checks have passed.
3. Wait until the **Release** workflow has tested, built and signed everything.
   It leaves a draft on the Releases page.
4. Look at the draft and publish it. Installed copies find the new version
   within a day.

Nothing reaches anyone before step 4.

## Prepare a version

`Cargo.toml` has the version. It is always three numbers, such as `0.2.0`,
without additions like `-beta`. `Cargo.lock`, the
[changelog](../CHANGELOG.md) and the description for software centres repeat
it, and [packaging/release.py](../packaging/release.py) keeps them the same.

Changes that people notice go under **Unreleased** in the changelog when they
are made. That text becomes the text of the release, so use complete links in
it. Links to files of the repository would not work there.

Git puts the entry of a pull request that is older than the last release under
the released version, without a conflict. Move it back to **Unreleased** before
you prepare the next one.

The workflow moves these entries under the new version, writes the version to
the other files and pushes a branch such as `release/v0.2.0`. The commit
carries the name of the person who started it. As long as nothing has been
released, it takes the version that is already in `Cargo.toml`.

The same without GitHub:

```sh
python3 packaging/release.py prepare minor   # or patch, major, 0.2.0
python3 packaging/release.py check
```

It says what is missing and changes nothing if the version cannot be right.
Commit the four files and open a pull request to `master`.

## Merge it

The merge starts the [Release workflow](../.github/workflows/release.yml),
because it adds a version to the changelog that has no tag yet. Other changes
to the changelog end it after a few seconds. Its jobs are:

| Job | What it does |
|---|---|
| `version` | Checks that all files have the same version and that it is not released yet. |
| `build` | Runs all checks again and builds the packages. |
| `sign` | Writes `update.toml` with the size and the SHA-256 of each package and signs it. |
| `publish` | Attests where the files come from and creates the draft. |

Installed copies read `update.toml` and accept it only with a signature of a key
they know. They check the package against it before they install anything.

## Review and publish

The draft is on the Releases page, where only maintainers see it. Read its
text and try the packages. This checks all files of the draft at once:

```sh
gh release download v0.2.0 --clobber --dir target/packages
python3 packaging/release.py verify target/packages/update.toml --packages target/packages
(cd target/packages && sha256sum --check SHA256SUMS)
```

Then edit the draft and choose **Publish release**. Keep **Set as the latest
release** selected, because installed copies only look at that one, and leave
**Set as a pre-release** empty.

Publishing creates the tag `v0.2.0` on the commit that was built. To see the
update without waiting, choose **Check now** in the preferences of an older
copy.

## When something fails

Until you publish, nothing has happened to anyone, and every step can be
repeated.

| What happened | What to do |
|---|---|
| **Prepare release** stops | The message names the file. It wants at least one entry under **Unreleased**, and no branch left from an earlier try. |
| The pull request has conflicts | Close it, delete its branch and prepare the version again. |
| The run after the merge ends at once | The job `version` says why. If the version is missing on the Releases page, start **Release** by hand. |
| A download or a machine failed | Choose **Re-run failed jobs** in that run. |
| A test or a build failed | Correct it on `master`, then start **Release** by hand. |
| `sign` failed | The key is missing or is not in `packaging/update-key.pub`. See [The signing key](#the-signing-key). After changing only the secret, **Re-run failed jobs** is enough. |
| The draft is wrong | Correct it on `master` and move the entry for it from **Unreleased** to the version. Then start **Release** by hand. |

To start it by hand, open **Actions → Release → Run workflow** on `master`. It
builds the newest commit and replaces the draft of the same version. It never
changes a published release. To give up a version, delete the draft and prepare
the next one. The number stays unused.

If `sign` or `publish` runs again, it uses the packages that were already built.

## Take back a bad release

1. Edit the release on GitHub, select **Set as a pre-release** and save it.
   The release before it becomes the latest one again, and copies that look for
   updates from now on do not get the bad version. One that has downloaded it
   already can still install it until its next check, usually within a day.
2. So correct the problem soon and release the next version. Copies that already have
   the bad one update to it. They never go back to an older version, and they
   ignore a second release with the same number.

Leave the bad release and its tag where they are. Without the tag, **Release**
could build the same version again. If a package is dangerous, delete its file
from the release.

## The signing key

Installed copies accept an update only if one of the keys in
[packaging/update-key.pub](../packaging/update-key.pub) signed it. That file has
the public halves and is part of the program. The private half is an Ed25519
key in PEM form. It is stored on GitHub as the secret `UPDATE_KEY` of the
environment `release`, which only runs from `master` can use. Only the job
`sign` gets it.

Whoever has this key and can also change the releases or your connection to
GitHub can install programs on every computer with Marslight. Never put it into
the repository, a log or a message.

**Keep a backup** in a password manager or on an offline drive, because GitHub
never shows a secret again. This prints the public half of a key, on Windows in
Git Bash. A good backup prints a line of `packaging/update-key.pub`.

```sh
openssl pkey -in ~/key.pem -pubout -outform DER | tail -c 32 | base64
```

**Replace it** with a release that has the new key but is signed with both:

1. Create the new key outside the repository, and put its public half in the
   place of the old line in `packaging/update-key.pub`.

   ```sh
   openssl genpkey -algorithm ed25519 -out ~/new.pem
   ```

2. Store both keys in the secret, put the new one with the backup and make a
   release.

   ```sh
   cat ~/key.pem ~/new.pem | gh secret set UPDATE_KEY --env release
   ```

3. Before you publish the draft, check that copies of the version before it
   accept it too. They only know the old key.

   ```sh
   git show v0.1.0:packaging/update-key.pub > target/old.pub
   python3 packaging/release.py verify target/packages/update.toml --public-key target/old.pub
   ```

Copies with that release accept only the new key from then on. Leave both keys
in the secret for the following releases. A computer that was off for a while
skips some, and only the old signature lets it follow. That is safe even if the
old key was stolen, because what counts is which key a copy accepts.

**If the key is lost**, on GitHub and in every backup, installed copies refuse
all further updates. Put a new key in the place of the old one, and ask people
in the text of the release and in the README to install that version by hand. If
only the backup is lost, releases still work, but step 2 is no longer possible.

## Releases of a fork

1. Set `repository` in `Cargo.toml` to the address of the fork. Copies look for
   updates there. It has to be public, or they find nothing.
2. Create a key as above and put its public half in the place of the line in
   `packaging/update-key.pub`.
3. On GitHub, open **Settings → Environments**, create `release` and allow only
   the branch `master`. Then store the key:

   ```sh
   gh secret set UPDATE_KEY --env release < ~/key.pem
   ```

4. Enable the workflows on the **Actions** tab. They expect that the main branch
   is called `master`.

Packages for a test can use another key without changing a file. Set
`MARSLIGHT_UPDATE_KEY` to the public half while building, and give
`packaging/release.py manifest` the private one in `UPDATE_KEY` and the public
one with `--public-key`.
