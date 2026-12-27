Another round of fixing things I found when I went back over it.

- home paths are caught in more places, like other disks, `/export`, or stuck to a `-I` compiler flag
- things nested too deep, more base64 files and submodules are now listed as not scanned instead of passing quietly
- comment lines are checked when git is going to keep them
- talking about the GPS field in a doc no longer counts as a photo location
- a blocked push gives advice that fits what blocked it
- the download is now the same build the tests run on

The download is for 64-bit Intel and AMD Linux. Unpack it, put `doxstop` somewhere on your `PATH`, then run
`doxstop init` once and `doxstop install` in each repository.

Still a safety net, not a guarantee, and there are probably things I haven't noticed yet.
