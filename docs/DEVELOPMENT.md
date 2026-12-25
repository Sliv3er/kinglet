# How Kinglet works

## The pieces

| File | Job |
| --- | --- |
| `src/imap.rs` | The mail engine: connections, folders, lists, moving, filtering |
| `src/filters.rs` | What a filter is, which messages it fits, and what cannot be saved |
| `src/smtp.rs` | Builds and sends messages |
| `src/mime.rs` | Reads messages and attachments |
| `src/richtext.rs` | Turns HTML or plain mail into safe text blocks |
| `src/page.rs` | Makes the HTML of a message safe for the web view |
| `src/autoconfig.rs` | Finds the servers for an address |
| `src/config.rs` | Files in `%APPDATA%\Kinglet`, passwords in the Credential Manager |
| `src/notify.rs` | Windows notifications |
| `src/app.rs` | Connects the engine to the window |
| `src/app/filtering.rs` | The three filter windows |
| `src/app/htmlview.rs` | The full HTML view |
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
3. Load their full headers and size, and run the filters over them in order (`Worker::apply`). The
   text of a message is only loaded when a Body rule decides. Inside a filter, marks and copies come
   before the move, whatever their order.
4. Store the new mark in `inbox-<account>.json`. If the connection broke before this, the next run
   does the same messages again, and those already moved are simply gone.
5. Select again, update the list, and only then show it and raise the alert.

If a message slips in between steps 2 and 5, the round starts again before anything is shown.
The mark belongs to one UIDVALIDITY. When the server renumbers the inbox, filtering starts fresh
from the newest message. When the server refuses a move, for example because the folder is gone, the
message stays in the inbox and the status line says so.

The other moments use the same `apply`: `Cmd::Archive` before it archives, `after_sending` on the copy
in the Sent folder, and `periodic` every ten minutes on the inbox. The periodic run keeps what it
knows about each message, so only new ones are loaded. A periodic filter cannot copy or forward,
which would repeat for ever, and a forwarded message carries a mark that stops two mailboxes from
forwarding to each other.

Moves use `MOVE` when the server has it, otherwise copy, mark and `UID EXPUNGE`. Without UIDPLUS a
plain `EXPUNGE` only runs when no other program has marked messages for deletion.

## Finding the servers

`autoconfig::lookup` asks Mozilla's database about the domain first. If that has nothing, it asks
three sources at once and takes the first of this list that answers: the `config-v1.1.xml` the domain
publishes, the database again for the provider behind the domain's MX record, and the usual server
names, tried with a connection.

## The HTML view

The web view is a window of its own over the message text, so nothing of ours can be drawn over it. It
hides while the main window asks a question. The page comes from an address that only exists inside
the program (`http://mail.localhost/`). Three things keep it quiet: `page::build` removes scripts,
frames and automatic redirects, the Content-Security-Policy only allows pictures,
styles and fonts, and JavaScript is off. Every other navigation is cancelled and given to the same
code that opens links from the text.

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
| `live_filters` | Filtering at every moment, each action, a missing folder, after a restart and on request |
| `live_wrong_password_and_lost_server` | Refused sign-in, reconnecting |
| `live_internet` | Finding known, hosted and unknown providers. Needs the internet |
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
file dialogs, notifications, the HTML view).
