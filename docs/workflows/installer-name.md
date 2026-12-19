# Adding or renaming something the installer puts on a machine

A firewall rule, a registry key, a folder, a kernel object, a start-up entry.

1. **Qualify the name.** Anything in a shared namespace carries `KeyErrorFinn` ([RULES](../RULES.md)). Add it to the
   table in the README ("Names that carry the author's name").
2. **Install and uninstall.** Add it to `src-tauri/installer-hooks.nsh` in both directions. The uninstaller must remove
   everything the installer and the app add.
3. **Migrate.** If it replaces an older name, delete the old one in the installer hooks (filter a firewall rule by
   `program=` so another program's rule of the same name is never touched).
4. **App side.** Use the same name in the code (`crates/crosswire-core/src/firewall.rs`, `vcam.rs`, `src-tauri`) and
   in the DLL if it uses it (`crates/crosswire-vcam`).
5. **Test on a clean machine.** Install, run, uninstall, and check that nothing is left. A Hyper-V VM with a checkpoint
   is ideal (`scripts/deploy-vm.ps1`). Say in the pull request what you tested; CI only builds the installer.
