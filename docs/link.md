# Ableton Link

Ableton Link keeps apps on the same network in time: they share a tempo, and their beats and
bars line up. Lasair follows Link through the [Beat](operators/sig/beat.md) operator: set its
**Source** to `link`. Its `beat`, `bar`, phase and pulse channels are then the session's, and
everything clocked from it (LFOs, quantised launches, the Stage's autopilot) plays in time
with the other Link apps.

- **Tempo.** Joining takes the session's tempo. Change **BPM** or tap **Tap** afterwards and the
  new tempo is proposed to every app in the session; the last change wins, as in any Link app.
- **Bars.** Beats line up with the session's at the length of a bar (**Beats per bar**), so a
  bar starts with the other apps' bars.
- **Reset** holds the beat at 0 and lets go onto the session's beat. **Nudge** and **Resync**
  do nothing with Link: the session keeps the time.
- **Offline renders** (`lasair render`, batch) run at **BPM**, without Link, so a render is
  the same every time.
- **Start and stop.** Turn on **Start/Stop Sync** and the Beat follows the session's transport
  too. While the session is stopped the beat holds still: its channels keep their values and no
  beat or bar pulse fires. When the session starts, the beat starts at the session's next bar.
  In a session that already plays, it starts at the next bar as well. Off (the default), the
  beat always runs. Other apps share their start and stop only if their own start/stop sync is
  on. Lasair follows only: it does not start or stop them, so with nobody else in the session
  the beat stays held.
- **Joining and leaving.** Lasair joins Link when a Beat operator follows it, on a thread of its
  own: until it has joined (a moment), the Beat runs at **BPM** (with **Start/Stop Sync**, it
  holds still). About two seconds after the last Beat stopped following Link (another source,
  the operator deleted, another project opened), Lasair leaves the session and the other apps
  stop counting it. Following Link again joins again, and takes the session's tempo again. It
  also leaves when it quits.

## The plugin

Link is licensed under the GPL (version 2 or later), and Lasair's core is not. So Link is an
optional plugin (PRD A14, A115): a library of its own, GPL-2.0-or-later, that Lasair loads
when a Beat operator first follows Link. Nothing of Link is built into Lasair itself.

**Install it.** Copy `liblsr_plugin_link.dylib` into the Plugins folder of Lasair's settings
folder, and start Lasair again:

| System | Folder |
|---|---|
| macOS | `~/Library/Application Support/Lasair/Plugins` |
| Windows | `%APPDATA%\Lasair\Plugins` (`lsr_plugin_link.dll`) |
| Linux | `~/.config/lasair/Plugins` (`liblsr_plugin_link.so`) |

Lasair also looks in the folder the `LASAIR_PLUGINS` environment variable names, next to its
executable, and (macOS) in its bundle's `Contents/PlugIns`. Without the plugin, a Beat operator
set to `link` shows an error naming the folder; install it and start Lasair again. A plugin
built for another version of Lasair is refused with a message.

On macOS a plugin you downloaded carries the quarantine flag, and macOS may refuse to load it.
Clear the flag once: `xattr -d com.apple.quarantine liblsr_plugin_link.dylib`. The build
script signs the library ad hoc, which is all macOS asks of a library loaded this way.

Loading a library runs its code: put only the plugin you built or downloaded from the
Lasair project in those folders.

**Build it** (Xcode's command line tools on macOS; a C++17 compiler elsewhere):

```sh
packaging/link/build-plugin.sh dist/link-plugin
```

It fetches Ableton Link 4.1.1 and the asio version Link names (pinned with their SHA-256 in
`packaging/link/link.env`), builds `crates/lsr-plugin-link`, and puts the library in the
folder with the GPL, Ableton's licence notice, asio's licence (Boost Software Licence) and
the complete source in `source/`: the plugin crate, Link's and asio's archives as fetched, and
the scripts. CI builds and tests it on macOS and Windows and keeps both as artifacts. On
Windows, run the script in Git Bash, with Visual Studio's C++ build tools installed.

The plugin is distributed on its own, never in one bundle with a plugin under other terms
(such as one built on a proprietary SDK). Lasair's own licence (MIT or Apache-2.0) is
compatible with the GPL; this keeps the GPL's terms to the plugin and what is shipped with it.

Without the fetched source, `cargo build --workspace` builds the plugin crate as a stub that
says Link is not in it, so the workspace builds anywhere.

## Notes

- Link uses the local network (multicast discovery on UDP port 20808). macOS may ask whether
  Lasair may find devices on the local network the first time.
- The tests that join a Link session run only when asked (`cargo test -p lsr-plugin-link --
  --ignored`), since they would move the tempo of any Link app on your network; CI runs them.
- Windows: CI builds the plugin and runs its tests; it has not been tried beside another Link
  app there yet. Windows' firewall may ask whether Lasair may use the network.
