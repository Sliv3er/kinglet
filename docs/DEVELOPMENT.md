# How Kinglet works

## The pieces

| File | Job |
| --- | --- |
| `src/imap.rs` | The mail engine: connections, folders, lists, moving, filtering |
| `src/filters.rs` | What a filter is and which messages it fits |
| `src/smtp.rs` | Builds and sends messages |
| `src/mime.rs` | Reads messages and attachments |
| `src/richtext.rs` | Turns HTML or plain mail into safe text blocks |
| `src/autoconfig.rs` | Finds the servers for an address |
| `src/config.rs` | Files in `%APPDATA%\Kinglet`, passwords in the Credential Manager |
| `src/notify.rs` | Windows notifications |
| `src/app.rs`, `src/app/filtering.rs` | Connects the engine to the window |
| `ui/*.slint` | The windows |

## The engine

Each account has two connections, like Thunderbird:

- The **worker** takes commands (`model::Cmd`) from a queue, one after the other, and answers with
  events (`model::Event`). When a connection turns out to be dead it connects again and repeats the
  command once. Reads and refreshes that a later one replaces are skipped.
- The **watcher** waits in IDLE on the inbox and tells the worker to refresh when something changes.
  It reconnects by itself, waiting longer after each failure, up to five minutes. A server without
  IDLE is asked every minute.

Events reach the window's thread through `slint::invoke_from_event_loop`. The window shows a change
at once, and the server's answer corrects it if needed.

## The path of a new message

`Worker::refresh` handles the inbox in this order, so a filtered message is never seen:

1. Select the inbox.
2. Fetch the headers of messages above the *mark*, the last UID the filters have seen.
3. Give each message to the first filter that fits: flags first, then the move.
4. Store the new mark in `inbox-<account>.json`. If the connection broke before this, the next run
   does the same messages again, and those already moved are simply gone.
5. Select again, update the list, and only then show it and raise the alert.

If a message slips in between steps 2 and 5, the round starts again before anything is shown.
The mark belongs to one UIDVALIDITY. When the server renumbers the inbox, filtering starts fresh
from the newest message. When the server refuses a move, for example because the folder is gone, the
message stays in the inbox and the status line says so.

Moves use `MOVE` when the server has it, otherwise copy, mark and `UID EXPUNGE`. Without UIDPLUS a
plain `EXPUNGE` only runs when no other program has marked messages for deletion.

## Testing

```powershell
cargo test
```

runs the unit tests. The others talk to a real IMAP and SMTP server on this computer, with invented
mailboxes that live in memory. It needs Python 3.12 or later, once:

```powershell
python -m venv devserver\.venv
devserver\.venv\Scripts\pip install -r devserver\requirements.txt
```

```powershell
cargo test live -- --ignored --test-threads=1
```

| Test | Checks |
| --- | --- |
| `live_mailbox` | Folders, pages, reading, flags, moving, deleting |
| `live_conversation` | Drafts, sending, live arrival at a second account |
| `live_filters` | Filtering live, after a restart and on request, and a missing folder |
| `live_wrong_password_and_lost_server` | Refused sign-in, reconnecting |
| `live_internet` | The provider database over TLS. Needs the internet |
| `live_window` | The whole program without a screen, driven with mouse and keyboard events |

Set `KINGLET_SHOTS` to a folder and `live_window` saves a picture of every step.

To try the program by hand, start the server in one terminal and Kinglet in another:

```powershell
devserver\.venv\Scripts\python devserver\server.py
```

```powershell
$env:KINGLET_DATA = "$PWD\target\demo"; cargo test demo_on -- --ignored; cargo run
```

`devserver\.venv\Scripts\python devserver\deliver.py sara "Some subject"`, run in the `devserver`
folder, delivers a message to the open window. `cargo test demo_off -- --ignored` removes the demo
accounts and their stored passwords.

What the tests do not cover: signing in to a real provider, and what Windows itself draws (menus,
file dialogs, notifications).
