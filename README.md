# unLocked

Windows says "The action can't be completed because the file is open in another program" and doesn't tell you which program. unLocked finds it and lets you close it or release the file.

It's a single ~400 KB exe with no installer or runtime. It sits in the tray using under 1 MB of RAM and no CPU while idle.

## Download

Get `unLocked.exe` from the [latest release](https://github.com/heyEnvy/unLocked/releases/latest) and double-click it. There's nothing to install. Its icon appears in the tray, which may be hidden under the `^` arrow.

The first time you run it, Windows may say "Windows protected your PC", because the exe isn't signed. Click **More info**, then **Run anyway**.

Move the exe somewhere it can stay (a folder in Documents works) before you turn on Start with Windows, since Windows remembers where it was.

## What it does

When Explorer shows the *File In Use* or *Folder In Use* dialog, unLocked opens a small window next to it listing the process that has the file open. Free the file there, then click **Try Again** in the Windows dialog.

You can also check any file, folder or drive yourself: right-click it and pick "What's locking this?".

Opened on an installed app's folder, unLocked offers an **Uninstall...** button. It closes everything running from that folder and then starts the app's own uninstaller.

The tray menu has an *Eject drive* list for USB and removable drives. If Windows refuses to eject one, unLocked shows what's using it and lets you try again.

Ports work the same way. When a dev server says "port 3000 is already in use", pick *Ports in use...* from the tray menu. It lists every TCP port open for connections and every UDP port, with the app holding each one, so you can close or end that app from the list. `unlocked --port 3000` opens the list for just that port.

For files held by system processes that can't be closed, you can schedule the file to be deleted on the next reboot.

When several apps are listed, select the rows you want before using these buttons:

| Button | What it does |
|---|---|
| Close app | Asks the app to close, the same as clicking its X. Start with this one. For Explorer, only the folder windows showing the locked path are closed. |
| End process | Kills the process. Anything unsaved in it is lost. |
| Release handle | Closes just the file handle and leaves the app running. The app isn't told, so it may crash or lose changes. |
| Run as admin | Scans again with admin rights, which shows locks held by elevated apps and services. |

unLocked finds open file and folder handles (including a terminal whose current directory is inside the folder), programs running from the folder, and loaded DLLs.

## Usage

Run `unlocked.exe` and a padlock shows up in the tray. Its menu lets you add "What's locking this?" to the right-click menu (on Windows 11 it's under *Show more options*), start unLocked with Windows, eject drives, and see which apps are using ports.

Command line:

```
unlocked                    tray icon + File In Use watcher
unlocked <path>             show what's locking a file, folder or drive
unlocked --eject E          eject drive E:, showing what blocks it if Windows refuses
unlocked --list <path>      print holders to stdout (for scripts)
unlocked --port [n]         show what's using port n, or every port in use
unlocked --list-ports [n]   print port owners to stdout
```

The only settings are the right-click entry and the startup entry, both stored under `HKCU` in the registry.

## Limits

- Without admin rights you can't see locks held by elevated apps and services. Use **Run as admin**, or *Restart as administrator* from the tray menu.
- The dialog watcher only recognizes the English dialog titles.
- Some handles block forever when asked for their name, usually a program watching a folder with a synchronous `ReadDirectoryChangesW`. unLocked gives up on those after 250 ms instead of hanging, so that program won't be listed.

## Build

```
cargo build --release
```

I build it with the GNU toolchain (`stable-x86_64-pc-windows-gnu`). MSVC should work too but I haven't tried it. The exe ends up in `target\release\unlocked.exe`.

## How it works

The tray is a hidden window with a `SetWinEventHook(EVENT_OBJECT_SHOW)` hook that waits for Explorer's `OperationStatusWindow` to appear, then polls its title while it's open. The locked item's name is read from the dialog with UI Automation.

A scan reads the system handle table with `NtQuerySystemInformation` and resolves handle names on a separate thread with a timeout. It also checks each process's exe and loaded modules, and compares everything as NT paths.

Ports come from `GetExtendedTcpTable` and `GetExtendedUdpTable`, which list the owning process of each port without needing admin rights.

Each scan runs in its own short-lived process, so nothing the scan opens can keep your file locked after the window closes.

MIT licensed.
