First version. It blocks commits and pushes that contain secrets, words from your private list, home folder paths
or photo and video location data, and warns about email addresses.

The download is for 64-bit Intel and AMD Linux. Unpack it, put `doxstop` somewhere on your `PATH`, then run
`doxstop init` once and `doxstop install` in each repository.

It's a safety net, not a guarantee. Read "What it won't do" in the README first.
