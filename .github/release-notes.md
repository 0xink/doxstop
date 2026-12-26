A small fix-up release. I went back over doxstop and found a few places where things could slip through, so if
you're on v0.1.0, grab this one.

- `#` lines in a `git commit -m` message are checked now
- commit messages that aren't UTF-8, and files with odd names, are no longer skipped quietly
- WSL and `/var/home` paths are caught
- reinstalling won't overwrite a hook you had before
- a blocked push tells you which commit to rewrite

The download is for 64-bit Intel and AMD Linux. Unpack it, put `doxstop` somewhere on your `PATH`, then run
`doxstop init` once and `doxstop install` in each repository.

Still a safety net, not a guarantee, and there are probably things I haven't noticed yet.
