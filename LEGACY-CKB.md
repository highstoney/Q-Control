# Experimental wired Scimitar RGB Elite (1b1c:1b8b)

This exact older wired model is the original Scimitar RGB Elite with twelve side buttons (see [Corsair specifications](https://www.corsair.com/uk/en/explorer/gamer/mice/product-information-scimitar-rgb-elite/)). It uses a different protocol from the Elite Wireless.
Q-Control does **not** send Bragi commands to it. The optional experimental
adapter reads a dedicated notification FIFO from the separately installed
[ckb-next](https://github.com/ckb-next/ckb-next) daemon. Upstream
[lists this PID as supported since v0.4.3](https://github.com/ckb-next/ckb-next/wiki/Supported-Mice)
with software-only playback. ckb-next is GPLv2, installed separately; no daemon
code is bundled or linked.

## Safe working option today

Install ckb-next from the distribution package manager (version 0.4.3 or newer).
Its GUI can configure the twelve side buttons, software macros, supported RGB
and sensitivity/DPI settings. Do not run that GUI together with the Q-Control
legacy notification adapter. No firmware or onboard save is required.

## Experimental Q-Control mapped side actions

The adapter and complete Q-Control input/mapping engine are tested with a
virtual 1b1c:1b8b in memory, not with a physical wired Elite yet.

1. Save your existing ckb-next profile in its GUI; close the GUI, keep the
   daemon running. Do not use any other program reading the dedicated FIFO.
2. Run `q-control --legacy-ckb-status` to verify one exact USB device and one
   root-owned daemon directory. Inspect `/dev/input/ckb*/productid` and
   select only the directory with product ID **1b8b**. Never guess its number.
3. In a terminal, set `CKB` to that exact verified directory. The following
   opt-in, volatile daemon command uses a new dedicated notification FIFO 9.
   It takes over the twelve thumb buttons and the `dpiup` button, without
   changing ordinary cursor/click buttons. These commands are the documented
   ckb-next text API; they do not save to hardware. Use a fresh daemon session
   with no active macros on these controls. If a custom macro is active,
   restore or disable it in the ckb-next GUI first.
   
   ```bash
   # EXAMPLE only: replace ckb1 with YOUR verified 1b8b node.
   CKB=/dev/input/ckb1
   test "$(cat "$CKB/productid")" = 1b8b || exit 1
   test -p "$CKB/cmd" && test -w "$CKB/cmd" || exit 1
   test ! -e "$CKB/notify9" || exit 1
   buttons="thumb1 thumb2 thumb3 thumb4 thumb5 thumb6 thumb7 thumb8 thumb9 thumb10 thumb11 thumb12 dpiup"
   timeout 3s sh -c 'printf "active notifyon 9\n" > "$1/cmd"' sh "$CKB" || exit 1
   timeout 3s sh -c 'printf "@9 notify %s unbind %s\n" "$2" "$2" > "$1/cmd"' sh "$CKB" "$buttons" || exit 1
   ```

4. Ensure Q-Control is not already running in its ordinary mode, then run
   `q-control --legacy-ckb-status` and `q-control --legacy-ckb`. This is a
   separate explicit launch mode, not the normal automatic Bragi mode.
   Q-Control reads only the verified dedicated FIFO. It uses its typed side
   actions and uinput output; the ordinary DPI-selector gestures use `dpiup`.
   Confirm this top-button notification on your hardware before relying on it. Start with an unassigned group and observe the thirteen button tiles flash on press/release, then test a harmless key binding. Unassigned/default side buttons are consumed by the daemon setup until restored; ordinary mouse cursor/click buttons remain unaffected.
   RGB and DPI sensitivity remain managed by ckb-next; Q-Control's lighting
   controls are preview-only here. Protected power/session actions are disabled
   because legacy notifications have not been independently hardware verified.
5. On Quit or disconnection Q-Control releases held output and stops reading.
   After unplug/reconnect, re-arm the dedicated FIFO and explicitly relaunch.
   To return to ckb-next, quit Q-Control, verify the same product ID again, then:
   ```bash
   test "$(cat "$CKB/productid")" = 1b8b || exit 1
   test -p "$CKB/cmd" && test -w "$CKB/cmd" || exit 1
   timeout 3s sh -c 'printf "notifyoff 9 rebind %s idle\n" "$2" > "$1/cmd"' sh "$CKB" "$buttons"
   ```
   Reopen ckb-next GUI and reapply your saved software profile to restore custom
   settings. Rebind restores defaults, not unknown prior custom bindings.
   Q-Control never writes the daemon command pipe or changes firmware,
   permissions, or other devices. If a setup command times out, run the cleanup step if the same verified node is still present or reopen ckb-next GUI to restore your saved profile. If setup is ambiguous or denied, stop rather
   than widening permissions. Follow ckb-next's documented group settings.

Reference: [official daemon interface and notification syntax](https://github.com/ckb-next/ckb-next/wiki/Maintainers-CKB-Daemon-Manual).
Run `q-control --legacy-ckb-selftest` for the synthetic mouse test; no actual
USB or desktop input access is performed. A real device test is still needed
for transport, all twelve side buttons, selector and disconnect behavior.
