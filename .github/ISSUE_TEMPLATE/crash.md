---
name: Crash
about: The title or victory.exe dies under Proton
labels: crash
---

**Exception address**: the address from the crash line (`... at +0x...`).
**The `victory-loader::crash` lines**: victory.exe names the faulting title code
in the log (`VICTORY_LOG_FILE`) — attach those lines with some context before
and after, plus the last frame line above them.

## What to do

- Do **not** attach the game's dump or any game files: this repository carries
  no game data, and reports with such attachments will be closed.
- Attach the `victory.log` lines around the crash (the loader's `crash` lines
  name the code, not the game's data).
- Say which flags were set; the `scripts/wine-city-proton.sh` defaults are the
  baseline to compare against.
- If it reproduces: does it reproduce without the flag in question
  (`FLAG=0 scripts/wine-city-proton.sh run`)?
