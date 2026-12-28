# How Kinglet works

## The pieces

| File | Job |
| --- | --- |
| `src/imap.rs` | The mail engine: folders, lists, moving, filtering |
| `src/reader.rs` | The second connection: messages, unread counts, loading ahead |
| `src/store.rs` | What is kept on disk, one SQLite file per account |
| `src/local.rs` | Local Folders: mail that is only on this computer |
| `src/net.rs` | Reaching a server: addresses, encryption |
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

What was seen before is on disk (`store::Store`) and shown before anything is asked. The window reads
it directly with `Engine::list` and `Engine::body`, then the server corrects it.

Each account has three connections:

- The **worker** takes commands (`model::Cmd`) from a queue and answers with events
  (`model::Event`). What the user does passes work nobody waits for. When a connection turns out to
  be dead it connects again and repeats the command once.
- The **reader** loads messages, so reading never waits for the worker. A message above 300 KB shows
  its text first and comes in pieces, and clicking another one interrupts it. When nobody waits it
  counts unread mail and loads ahead: the newest messages, then the first page of every folder. It
  sends several questions at once, because on a real line the way there and back costs more than
  the answer.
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

A move to `local::TRASH` is a download, a commit to `local-folders.db` that is read back, and only
then a deletion on the server. If the connection breaks in between, the message is in both places and
the next try keeps it once.

Moves use `MOVE` when the server has it, otherwise copy, mark and `UID EXPUNGE`. Without UIDPLUS a
plain `EXPUNGE` only runs when no other program has marked messages for deletion.

## Finding the servers

`autoconfig::lookup` starts everything at once and takes the most trusted answer:

1. 1&1 and IONOS by the domain's mail (MX) record. Mozilla's database only knows their oldest name.
2. Mozilla's database, for the domain.
3. The `config-v1.1.xml` the domain publishes itself.
4. Mozilla's database, for the provider in the mail record.
5. The usual names at the domain and at whoever receives its mail. Only servers that greet over a
   connection with a valid certificate count. A server outside the user's domain is shown and has to
   be confirmed, because a forged mail record could lead there.

When the account is added, both servers are tried at the same time. If sending fails on one of the
ports 465 and 587 the other is tried, and if it still fails the account works for reading.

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
| `live_local_trash` | Bringing mail to this computer, off the server, and back |
| `live_wrong_password_and_lost_server` | Refused sign-in, reconnecting |
| `live_speed` | Prints how long the user waits, with 120 ms to the server, 40 folders and 1600 messages |
| `live_ionos` | Connects to every 1&1 and IONOS server, without signing in. Needs the internet |
| `live_domains` | Prints what is found for the domains in `KINGLET_DOMAINS`. Needs the internet |
| `live_internet` | Finding known, hosted and unknown providers. Needs the internet |
| `live_window` | The whole program without a screen, driven with mouse and keyboard events |

Set `KINGLET_SHOTS` to a folder and `live_window` saves a picture of every step.

`server.py --slow` adds a large mailbox and the distance of a real provider on the ports 2143 and
2144. A server on the same computer hides every slow habit, so measure with this one.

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
