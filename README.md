<p align="center"><img src="assets/kinglet.png" width="128" alt="Kinglet: a small bird with a gold crown, sitting in an envelope"></p>

<h1 align="center">Kinglet</h1>

<p align="center">A small, native mail program for Windows, written in Rust.<br>One small file, nothing to install.</p>

![Reading a message in Kinglet](docs/images/reading.png)

Kinglet does the part of Thunderbird most people use every day: read, answer, sort and get told
about new mail. A kinglet is one of the smallest songbirds, which is the idea.

It is a new program written from scratch. It contains no Thunderbird code and is not connected to
Mozilla.

## What it does

- **Fast.** Folders and mail it has seen are kept on your computer and open at once. The newest
  messages are loaded before you click them, and a large attachment never holds up its text.
- **Several accounts**, with their inboxes together in one list or apart. Gmail and any other
  provider with IMAP and SMTP.
- **Finds the servers** from your address, also for a domain of your own at 1&1, IONOS, Google,
  Strato and many other providers.
- **New mail at once.** The server tells Kinglet when something arrives, and Windows shows an
  alert. Clicking it opens the message. The taskbar button flashes too.
- **Filters like Thunderbird's**, with the same rules and actions. They work before mail reaches
  the inbox.
- **Text first, full HTML with one click** for the messages that need it.
- **Conversations made simple:** reply, reply all, forward, drafts, attachments both ways.
- **Folders, stars, archive, moving, selecting many** messages, by mouse or keyboard.
- **Follows the light or dark setting** of Windows.

## Install

1. Download `Kinglet.exe` from the [latest release](https://github.com/Sliv3er/kinglet/releases/latest).
2. Put it wherever you like and open it. There is no installer.

It needs 64-bit Windows 10 or 11. The file is not signed, so Windows may say that it protected
your PC. Choose **More info**, then **Run anyway**, if you trust it. The release page lists the
SHA-256 of the file.

### Gmail

Google does not accept your normal password from mail programs like this one. You need an **app password**:

1. Turn on [two-step verification](https://myaccount.google.com/signinoptions/two-step-verification) in your Google account.
2. Create an app password at [myaccount.google.com/apppasswords](https://myaccount.google.com/apppasswords).
3. In Kinglet, enter your address and those 16 letters. The spaces do not matter.

### Other providers

Enter your address and password. If your provider offers app passwords, use one. If Kinglet does not
find the servers for sure, it shows what answered so you can check it. Any server that accepts a
password over IMAP should work.

**1&1 and IONOS:** use the address and password of the mailbox, not those of the customer account.
It works for addresses on your own domain too. Outlook.com and Microsoft 365 do not work, see
[Limits](#limits).

## Filters

They work like Thunderbird's, with the same two windows. Open **Filters › Message filters…**, or
right-click a message and choose **Create filter from message…**, which fills in the sender.

![The Filter Rules window](docs/images/filter-rules.png)

A filter has a name, one or more moments, rules and actions:

| Part | What you can choose |
| --- | --- |
| Apply filter when | Manually Run, Getting New Mail, Archiving, After Sending, Periodically (every 10 minutes, on the inbox) |
| Match | All of the rules, any of them, or every message |
| Look at | Subject, From, Body, Date, Priority, Status, To, Cc, To or Cc, Age In Days, Size, From/To/Cc/Bcc, Attachment Status, or any header line you name with **Customize…** |
| Condition | contains, doesn't contain, is, isn't, begins with, ends with, is before, is after, is higher or lower than, is greater or less than, depending on the field |
| Actions | Move or copy to a folder, forward, mark as read or unread, add a star, delete, stop filter execution |

**To send certain mail to the Trash instead of the inbox:** make a rule such as *From contains
shop.com*, choose *Move Message to* and a Trash, and press OK. There are two:

- **Trash on this PC (corbeille)** is under *Local Folders*. The message is saved on your computer
  first and then **deleted from the mail server**, so your phone no longer shows it either. It stays
  until you delete it. On Gmail it goes to Gmail's own Trash too, which empties itself after 30 days.
- **Trash on the mail server** is the one of your account. *Delete Message* does the same.

To put a message from this PC back, right-click it and choose **Move to › Inbox of …**. The filters
let it pass.

A new Date rule starts with yesterday. You can write dates as 2026-12-31 or 31/12/2026.

![The Message Filters window](docs/images/filters.png)

- Each account has its own filters. They run from top to bottom, and a message can be handled by
  several, until one moves it, deletes it or says stop.
- Capital letters make no difference.
- Filtered mail never appears in the inbox and raises no alert. **Filter Log** shows what each
  filter did since Kinglet was opened.
- Mail that arrived while Kinglet was closed is filtered when you open it. Mail that was already
  there is left alone until you choose a folder and press **Run Now**.
- **Run Now** also runs selected filters that are turned off.
- The Body rule reads the first 512 KB of a message.

Filters work **while Kinglet is running**. Your phone may show a message until then.

Thunderbird's rules about tags, spam status and the address book, and its actions for tags,
priority, spam status, threads and reply templates, are missing because Kinglet does not have those
things.

## Text or HTML

A message opens as text, with its headings, lists and links. The **Text / HTML** switch next to the
subject (Ctrl+H) shows the page as the sender designed it, with colours, layout and pictures.

![The same message as full HTML](docs/images/html.png)

The HTML view uses Microsoft Edge WebView2, which is part of Windows 11 and of most Windows 10
computers. It only runs while you use it. Scripts, frames and forms stay off, and links open in your
browser. Pictures come from the sender's server, which **can tell the sender that you opened the
message**. As text, nothing is loaded.

## Keyboard

| Key | Action |
| --- | --- |
| Ctrl+N | New message |
| Ctrl+R, Ctrl+Shift+R, Ctrl+L | Reply, reply all, forward |
| F5 | Get messages |
| Ctrl+H | Text or full HTML |
| Up and Down, or B and F | Previous and next message |
| Shift with those, Ctrl+A | Select several, select all |
| Delete, A | Delete, archive |
| M, S | Read or unread, star |
| Ctrl+Q | Quit |

## Privacy and safety

- Passwords are kept in the **Windows Credential Manager**, never in a file.
- **Nothing is loaded from the internet** when you open a message. Pictures and tracking pixels
  stay out until you switch that message to HTML. Scripts are never run.
- A link whose text shows one address but leads to another **asks before opening**.
- Connections are encrypted and the certificate is checked. Kinglet refuses to send a password
  without encryption, except to a server on the same computer.
- To find your servers it uses only the part after the @, never your full address. It asks
  [Mozilla's provider database](https://github.com/thunderbird/autoconfig), then that domain itself
  and its mail records, and last tries the usual server names there and at whoever receives its mail.
- Saved attachments carry the Windows mark for downloaded files, so its usual warnings still apply.

Settings are in `%APPDATA%\Kinglet`: accounts without passwords, filters, and how far the filters
got in each inbox. Your mail stays on the server. A copy of the lists and of the messages it has
loaded is in `%LOCALAPPDATA%\Kinglet\mail`, up to 500 MB for each account. Like in Thunderbird this
copy is **not encrypted**, so whoever can open your Windows account can read it. The HTML view keeps
its working files beside it and runs in private mode.

To remove Kinglet, first remove your accounts in the **Accounts** menu, which also deletes their
passwords and the copy of their mail. *Local Folders* stay, as they are the only place that mail is:
look through them before you go on. Then delete the exe and those two folders.

## Limits

- No search. Without a connection you can read what was loaded before, but not move or send.
- No Outlook.com or Microsoft 365. Microsoft only accepts OAuth sign-in there.
- Messages are written as plain text.
- Alerts and filters stop when the program is closed. If no alert appears, check **Settings › System ›
  Notifications** in Windows.
- It was tested against a local mail server, see [Testing](docs/DEVELOPMENT.md#testing).
  Please [report](https://github.com/Sliv3er/kinglet/issues) providers that misbehave.

## Build it yourself

You need [Rust](https://rustup.rs) 1.95 or later and the Visual Studio C++ build tools.

```powershell
git clone https://github.com/Sliv3er/kinglet
cd kinglet
cargo run
```

`.\build-release.ps1` makes the single file `dist\Kinglet.exe`. The tests, the local mail server
and the way the program is put together are described in [docs/DEVELOPMENT.md](docs/DEVELOPMENT.md).

## License

[MIT](LICENSE). The window is made with [Slint](https://slint.dev), under its royalty-free license.

<a href="https://slint.dev"><img src="https://raw.githubusercontent.com/slint-ui/slint/master/logo/MadeWithSlint-logo-light.svg" width="140" alt="Made with Slint"></a>
