# doxstop

[![CI](https://github.com/0xink/doxstop/actions/workflows/ci.yml/badge.svg)](https://github.com/0xink/doxstop/actions/workflows/ci.yml)
[![License](https://img.shields.io/github/license/0xink/doxstop?color=555)](LICENSE)
[![Release](https://img.shields.io/github/v/release/0xink/doxstop?color=555)](https://github.com/0xink/doxstop/releases/latest)

My git hooks for not leaking things. They stop a commit or push that has a secret, a personal detail, or a photo
that says where it was taken. It all stays on your machine.

![doxstop blocking a commit](docs/blocked.svg)

## What it catches
| Check | Result |
|---|---|
| API keys and tokens, using the [gitleaks](https://github.com/gitleaks/gitleaks) rules | blocks |
| Key files ending in `.p12` or `.pfx` | blocks |
| Words on your private list: real name, old handles, employer | blocks |
| Home folder paths such as `/home/<you>`, including WSL and `/var/home` | blocks |
| Location data in JPEG, PNG, HEIC, WebP, MP4, MOV, MKV | blocks |
| Email addresses that are not `noreply` | warns |

It checks file contents, commit messages, author details, branch names and tags, and checks file names against your
private list. It looks inside zip files (including `.docx`), gzip, tar, compressed PNG and PDF text, and base64,
also when it is wrapped over several lines (including notebook outputs).

## Setup
On 64-bit Linux you can download a build from [Releases](https://github.com/0xink/doxstop/releases). To build it
yourself you need current stable Rust and Git.
```sh
cargo install --git https://github.com/0xink/doxstop
doxstop init       # creates your private list
doxstop install    # adds the hooks to the repository you are in
```
```sh
doxstop scan             # what is staged
doxstop scan --all       # every tracked and unignored file
doxstop scan --strict    # also fail if something could not be looked inside
doxstop uninstall        # remove the hooks
```
Set `DOXSTOP_STRICT=1` to make the hooks strict. Exit codes: `0` clean, `1` found something, `2` could not run.
A non-zero code stops Git.

### Your private list
`~/.config/doxstop/private.txt`, one term per line. It is readable only by you and belongs in no repository.
Short words match on their own (`ann` matches `ann_config`, not `channel`). Longer ones match anywhere. A line
such as `!yourhandle` marks a name as fine to publish. Your home folder and global Git email are added for you.
Matched text is never printed.

### False alarms
Add `doxstop:allow` to the line, or add `rule-id path` to `.doxstopallow`:
```
home-path tests/*
generic-api-key docs/example.md
```
Neither can silence your private list.

## How it works
- **Reads what Git will store**, not the files in your folder. Stage a secret, delete it from the file, and it is
  still caught.
- **Checks again on push**, one commit at a time, so something added and later deleted is still caught. It
  tells you which commit, because that's the one you have to rewrite.
- **Unpacks carefully.** Archive contents are never written to disk or run, and depth, size and entry count are
  capped against decompression bombs.

## What it won't do
It's a safety net, not a guarantee. Clean means doxstop found nothing, not that there is nothing to find. If a real
key ever got pushed, revoke it.

It can't:
- stop `git push --no-verify`, or protect clones and web edits where the hooks are not installed
- read text drawn in images, such as a screenshot of a terminal
- open encrypted files
- catch a secret that is split, scrambled or encrypted
- catch a private word spelled differently (`Stefan` will not match `Ștefan`: list both)

Rough edges (only the ones I've noticed so far, there are probably more):
- Files over 50 MB are not scanned, which includes many phone videos. Archives also have size limits.
- 7z, rar, xz, zstd and bzip2 are not opened.
- Anything it could not open is listed, but **passes unless you use strict mode**.
- Submodules are listed, not looked inside.
- Photos whose EXIF is damaged, or written in a way the reader can't follow, are listed as "photo metadata not
  read". They also pass unless you use strict mode.
- In lockfiles, `node_modules`, Python libraries and the other paths gitleaks skips, only tokens with a
  recognisable format are caught. Rules that go by a nearby word, such as `password = ...`, and plain hex values
  are left out there, because checksums set them off.
- UTF-16 text without a byte-order mark, and URL-safe base64, are not decoded. Neither is base64 straight after an
  `=`, as in `KEY=...`, or wrapped base64 with something else on every line, such as `> ` in a quoted email.
- Commit messages that are not UTF-8 are checked, but a private word with an accented letter is missed in them.
- In PDFs only zlib-compressed streams are unpacked, and photos inside documents are only checked where the
  document is a zip.
- Home paths with common example names (`user`, `alice`, `runner`) or non-Latin account names are not flagged by
  the general rule. Your own home folder still is.
- Home folders in unusual places, such as `/srv/files/home/<you>`, are not flagged by the general rule either. It
  knows the common ones, like `/mnt/backup`, `/export` and `/Volumes/<disk>`.
- File names are only checked against your private list and for key files, so a token used as a file name is missed
  and printed. A compressed key file such as `key.p12.gz` is missed too.
- Private words shorter than 3 characters are ignored.
- `rebase`, `cherry-pick` and `revert` can create commits without running commit hooks. The push check covers them.
- `.doxstopallow` lives in the repository, so review changes to it like code.
- Developed and tested on Linux only. Video and photo formats were tested with generated files, not camera output.
  HEIC is untested by this project's tests.

## It watches itself
This repo has doxstop's own hooks on it, and CI runs it over its own source. The fake secrets in the tests are
glued together at run time, so it doesn't trip over them. One gitleaks rule matches its own definition, so that one
is in `.doxstopallow`.

This was mostly a learning project and I'm still learning. I tried my best with it, so if you spot something I got
wrong, I'd like to hear about it.

## Develop
```sh
cargo test
cargo clippy --all-targets -- -D warnings
```

## Credits
Secret rules from [gitleaks](https://github.com/gitleaks/gitleaks) (MIT, [licence](vendor/LICENSE-gitleaks)).
EXIF reading by [kamadak-exif](https://github.com/kamadak/exif-rs). Everything else is [MIT](LICENSE).
