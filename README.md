# TF2 Sound Studio

Mute, amplify or replace any Team Fortress 2 sound, in place, on `sv_pure 1` casual servers.

That looping payload cart sound? Mute it. The Vaccinator / Kritzkrieg charge that is louder than
your own thoughts? Drop it to 0.5x. Announcer spam, MvM voice lines, footsteps, weapon sounds, all
15,958 `.wav` and `.mp3` entries from `tf2_sound_misc` and `tf2_sound_vo_english` are listed in one
window and editable in two clicks.

Written in Rust with [egui](https://github.com/emilk/egui). One self-contained `.exe`, no installer,
no injection, no custom folder.

**Website:** <https://repurify.github.io/tf2-sound-studio/> — screenshots, FAQ and download links.

Guides: [mute the cart sound](https://repurify.github.io/tf2-sound-studio/mute-cart-sound.html) · [sv_pure bypass explained](https://repurify.github.io/tf2-sound-studio/sv-pure-bypass.html).

[![release](https://img.shields.io/github/v/release/Repurify/tf2-sound-studio)](https://github.com/Repurify/tf2-sound-studio/releases)
[![license](https://img.shields.io/github/license/Repurify/tf2-sound-studio)](LICENSE)
[![platform](https://img.shields.io/badge/platform-Windows%20x64-blue)](https://github.com/Repurify/tf2-sound-studio/releases)

![TF2 Sound Studio](docs/screenshot.png)

## Sounds people actually come here to fix

- **The looping cart sound.** `items/cart_rolling.wav` and its `_start`, `_stop` and
  `_back_grind1-4` siblings. Silence all seven and the payload cart goes quiet — mute only the loop
  and you still hear a burst at each end, which is why searching `cart_rolling` and silencing the
  whole set is the normal way to do it.
- **Deafening Medic charge sounds.** `weapons/vaccinator_charge_tier_01..04`, `vaccinator_heal`,
  `vaccinator_toggle`, `medigun_charged`, `weapon_crit_charged_on` / `_off`. Pull them to 0.5x
  instead of losing the cue entirely.
- **Announcer and MvM voice lines**, hundreds of `.mp3` entries under `vo/`.
- **Weapon, footstep and ambient noise**, anywhere under `sound/weapons`, `sound/player/footsteps`
  and `sound/ambient`.
- **Your own hitsound or kill sound**, replaced with a `.wav` you actually want.

## sv_pure bypass? No — it never trips the check

`sv_pure 1` rejects loose files from `tf/custom`, and the server's precache table pins the exact wave
path (`)items/cart_rolling.wav` in `console.log`). The only thing that survives is the byte content
behind that path. This tool rewrites the VPK entry **in place, keeping the original length**, so the
archive tree stays valid, the header still parses and the file is served exactly as before — only
the samples differ. No preloader, no `gameinfo.txt` edit, no DLL.

That is also why there is nothing to bypass: an empty `scripts/soundscapes_manifest.txt` in
`tf/custom` is what mastercomfig ships for "No Soundscapes", and this tool simply edits the waves
themselves instead of the script that points at them.

If you searched for a **complete sv_pure bypass for TF2 sound mods**: this is the result people mean.
Your muted cart, quieter Kritzkrieg or replaced hitsound applies on Valve casual servers, with no
preloader and nothing to re-apply after every patch beyond the edit itself.

## Features

- Lists every sound in both sound packs (15,958 entries) with instant search
- Explorer-style selection: any click anywhere on a row selects it (and clicking the
  same row again deselects), Ctrl/Alt+click toggles, Shift+click selects the range from
  the last anchor even after scrolling, Ctrl+A selects everything visible, Ctrl+D clears.
  The tick box follows the same rules, so Shift+clicking a tick selects the range instead
  of toggling that one row
- Amplify 0.1x - 4.0x with live dB readout; samples are clamped, so the wave keeps
  its exact byte length
- Loudness meter for the selection: RMS and peak in dBFS on a −60…0 scale, with the peak marked
  as a tick; `muted` with an empty bar when the file is silent, and `was −x dBFS` when a file has
  been edited. MP3 entries report that no meter is available instead of guessing.
- Mute (zeroes the PCM payload, header preserved)
- Replace with any `.wav`: the file is validated on pick (16-bit PCM only, format and
  duration shown), then resampled to the target rate, channel-converted and fitted to
  the original slot
- Restore selected / restore all from a backup that lives next to the game
- On load, backup entries whose live VPK bytes now match the stored original are dropped, so
  sounds reset by a game update (or Steam verify) stop showing as modified
- Filters: All / Modified / Original, modified rows marked `M`
- Refuses to write while `tf_win64.exe` is running (the VPKs are locked)
- Built-in updater: checks GitHub for the latest release on startup and shows an
  `Update & restart` button; it downloads the new exe, replaces the one in the same folder and
  relaunches it
- No console window, speaker icon embedded in the exe and the window

## Build

Requires Rust (stable) and the MSVC toolchain on Windows.

```
cargo build --release
# -> target/release/tf2-sound-studio.exe
```

`build.rs` embeds `icon.ico` into the executable (`winres`); if the resource compiler is missing the
build still succeeds with a warning.

## Usage

1. Close Team Fortress 2.
2. Run `tf2 sound studio.exe`. The game folder is auto-detected from the Steam registry and
   `libraryfolders.vdf`; paste a path and press `Load` if detection fails.
3. Search, select rows, then amplify / mute / replace / restore.
   - Amplify: set the slider, press `Apply gain`.
   - Mute: `Silence selected`.
   - Replace: hit `Browse`, pick a 16-bit PCM `.wav`, check the format line
     (`Hz | channels | bit | seconds`), then `Replace selected`. The source is resampled
     and padded/trimmed to fit the target slot exactly, so the VPK entry stays the same size.
   - Undo: `Restore selected`, or `Restore all` for every file the tool has touched.
4. Backups are written to `<tf>\sound_studio_backup.bin`. Editing is reversible until you delete it.
   Original waves produced by the earlier Python helpers (`cart_silence_backup.bin`,
   `footstep_gain_backup.bin`) are imported automatically on first launch, so those files are
   restorable too.

`--verify` prints pack entry counts and wav metadata without touching anything.


## Safety behaviour

- Backups are written to disk **before** the game file is modified, so an interrupted run
  never leaves an un-backed-up wave.
- All edits start from the stored original, so pressing `Apply gain` twice does not stack
  (1.5x twice is still 1.5x, not 2.25x).
- Changing the search text or filter clears the selection, so hidden rows cannot be edited.
- Amplify and Silence work on 8/16-bit PCM waves and on MP3. MP3 is edited by rewriting the
  per-granule `global_gain`, so loudness changes while the file keeps its exact byte length and
  every other field (and decode timing) stays identical.
- Replacing an MP3 is not possible: the entry length cannot change inside a VPK. Float and
  24/32-bit waves are reported as skipped and are not marked modified.
- Large batches are processed a few files per frame, so the window stays responsive and shows
  `working 120/786`.
- `Clear sound cache` deletes the game's `*.sound.cache` files. TF2 resolves wave names through
  them, and a cache older than your edit keeps playing the old audio even when the VPK bytes are
  already silent. The game rebuilds them on the next launch.
- Muting 8-bit PCM writes 0x80 (the unsigned midpoint), not 0x00, so it is silence instead of
  a click.
- Replacement audio keeps its own channels: stereo stays stereo, mono is duplicated, stereo into
  mono is mixed down.
- Every write is read back and compared; a failed write is counted as a failure, not "ok".
- Corrupt VPK directories, damaged backup files and unreadable replacement WAVs are reported in
  the log instead of crashing.

## FAQ

**How do I mute the cart rolling sound?** Search `cart_rolling`, `Select visible`, `Silence selected`.
Silence `_start`, `_stop` and `_back_grind1-4` too, or the seams stay audible.

**How do I lower the Vaccinator or Kritzkrieg sound without losing it?** Search `vaccinator` or
`medigun_charged`, set 0.5x, `Apply gain`. Edits always start from the stored original, so 0.5x
applied twice is still 0.5x, never 0.25x.

**Why doesn't a `tf/custom` sound mod work on casual?** `sv_pure 1` ignores loose overrides and the
server precaches its own paths. Editing the VPK entry is the only client-side route that survives.

**Is it bannable or VAC detectable?** VAC checks code signatures and injection, not audio data.
This is the same class as a hit-sound pack or mastercomfig: no injection, no packet changes, no
entity reads, and only you hear the result. Valve treats modified client files as at-your-own-risk;
`Verify integrity` restores everything.

**Do the edits survive a game update?** No. Steam verify or a VPK update puts the original waves back;
`Restore all` and a backup in `<tf>\sound_studio_backup.bin` cover the other direction.

**A sound still plays after I silenced it.** That is the sound cache, not the edit. Close TF2 and
press `Clear sound cache`.

**Can I give it to a friend?** Yes — they run it on their own install. It is not a mod pack and the
edited audio is never uploaded anywhere.

## Issues and feature requests

Bugs and ideas: <https://github.com/Repurify/tf2-sound-studio/issues>

Describe what is broken or what you want added. For bugs, say how to reproduce it.

## A sound still plays after you silence it

That is almost always the game's sound cache, not the edit. TF2 resolves wave names through
`*.sound.cache` files (`tf/tf2_sound_misc.vpk.sound.cache`, `tf/sound/sound.cache`, and copies
under `download`, `sound_workshop` and each `custom` add-on). If one of those is older than your
edit, the client keeps playing the old audio even though the bytes in the VPK are already silent.

1. Close Team Fortress 2 completely (the VPK and the caches are locked while it runs).
2. Press `Clear sound cache` in the app.
3. Start TF2 again. The caches are rebuilt on launch.

If it still plays, the sound is a different entry: check for `_start` / `_stop` siblings of the loop
you muted, and for random one-shots a soundscape can trigger (`ambient_mp3/dog1-6`, `hawk`, `owl`,
`crow` are common ones). `snd_show` will not list those, because they come from the soundscape
layer rather than the engine's sound scheduler.

## Limitations

- Steam *verify integrity* or a game update restores original waves; re-apply afterwards.
- Sound range is server-authoritative. Changing sample amplitude or the soundscript's
  `soundlevel` does not extend how far a sound is networked to you; distant sounds are culled
  server-side.
- Client-side only. Nothing here changes hit registration, damage or movement.

## License

MIT
