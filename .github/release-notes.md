More places where things could slip through, found by going over it again.

- `.gz` files made of several parts are read to the end, not only the first part
- a photo or text in base64 is caught when it's wrapped over several lines
- `.p12` and `.pfx` key files are blocked
- tokens in lockfiles, `node_modules` and similar places are caught now
- photos with metadata I can't read are listed instead of passing quietly
- commit message lines starting with "parent" or "tree" are checked on push
- a blocked push names the commit that added the file, not the merge
- commit messages that aren't UTF-8 no longer stop the commit

If you use strict mode, `.gz` files with junk or padding at the end, and photos with unreadable metadata, will now
block.

The download is for 64-bit Intel and AMD Linux. Unpack it, put `doxstop` somewhere on your `PATH`, then run
`doxstop init` once and `doxstop install` in each repository.

Still a safety net, not a guarantee, and there are probably things I haven't noticed yet.
