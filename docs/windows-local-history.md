# Windows local history

The optional history bridge reads an existing T3 Code database; it does not import or write conversations. The normal daemon-backed desktop continues to use its Akort state and workspace. The history view requires Node.js 22.13 or newer on `PATH`, with `node:sqlite` available, and a compatible T3 `statev2.sqlite` database.

From the repository root, with Rust, MSVC build tools, `protoc`, and the .NET Framework C# compiler installed, build the binaries and launcher in PowerShell:

```powershell
cargo build --locked -p akort-daemon -p akort-desktop --bins
& "$env:WINDIR\Microsoft.NET\Framework64\v4.0.30319\csc.exe" /nologo /target:winexe /out:scripts\windows\Akort.exe /reference:System.Management.dll /reference:System.Windows.Forms.dll scripts\windows\AkortLauncher.cs
.\scripts\windows\Akort.cmd
```

The launcher expects the debug binaries in `target\debug` and the bridge beside the launcher source. It starts or verifies an authenticated daemon on `127.0.0.1:50051`, then opens `akort-desktop.exe` with the bridge. `Akort.exe --check` checks or starts the daemon without opening the desktop. The launcher and bridge can be used from any working directory, but must remain in this repository layout.

Set `AKORT_STATE_DIR` and `AKORT_CHAT_WORKSPACE` to override the default `%LOCALAPPDATA%\Akort\state` and `%LOCALAPPDATA%\Akort\workspace` directories. Set `AKORT_PORT` to change the loopback port. Set `T3_HISTORY_DIR` to the directory containing `statev2.sqlite`; it defaults to `%USERPROFILE%\.t3\userdata`. Set these variables before launching; the daemon and desktop inherit their environment. Existing daemon-backed usage without history remains available through `scripts\Launch-AkortWindows.cmd` as described in the README.

The desktop invokes the bridge with `node --disable-warning=ExperimentalWarning history.cjs --stdin` and sends one JSON request on stdin. `projects` returns an array of `{id,title}`; `list` accepts `project`, `status`, and `offset` and returns up to 201 `{id,title}` rows; `messages` accepts `id` and `offset` and returns up to 21 `{role,text}` rows. The extra row signals another page. Errors return a nonzero exit status and no JSON response. Database access is read-only and queries use a read transaction. A `workspace` operation is reserved for a later `workspace.cjs` module, loaded only when that operation is requested; it is not included in this change.
