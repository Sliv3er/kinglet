<p align="center"><img src="assets/kinglet.png" width="128" alt="Kinglet: a small bird with a gold crown, sitting in an envelope"></p>

<h1 align="center">Kinglet</h1>

<p align="center">A small, native mail program for Windows, written in Rust.<br>One file, no browser engine inside, nothing to install.</p>

![Reading a message in Kinglet](docs/images/reading.png)

Kinglet does the part of Thunderbird most people use every day: read, answer, sort and get told
about new mail. A kinglet is one of the smallest songbirds, which is the idea.

It is a new program written from scratch. It contains no Thunderbird code and is not connected to
Mozilla.

## What it does

- **Several accounts**, with their inboxes together in one list or apart. Gmail and any other
  provider with IMAP and SMTP.
- **Finds the servers** from your address.
- **New mail at once.** The server tells Kinglet when something arrives, and Windows shows an
  alert. Clicking it opens the message. The taskbar button flashes too.
- **Filters** that move mail to Trash, Spam, Archive or any folder before it reaches the inbox.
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

Enter your address and password. If Kinglet does not know the provider, it shows the servers it
guessed so you can correct them. Outlook.com and Microsoft 365 do not work, see
[Limits](#limits).

## Filters

**Filters › Filters…** lists them. To start from a message, right-click it and choose
**Filter messages like this…**, which fills in the sender.

![Writing a filter](docs/images/new-filter.png)

| Field | Meaning |
| --- | --- |
| From has | Part of the sender's name or address |
| To or Cc has | Part of a recipient, handy for mailing lists |
| Subject has | Part of the subject |
| For | One account or all of them |
| Then | Trash, Spam, Archive, one of the account's folders, or stay in the inbox |

- Every field you fill must fit. Inside a field, commas mean "or": `news@shop.com, promo`.
- Capital letters make no difference.
- The first filter in the list that fits decides. **Move up** changes the order.
- Filtered mail never appears in the inbox and raises no alert. The status line says what was moved.
- Mail that arrived while Kinglet was closed is filtered when you open it. Mail that was already
  there before the first start is left alone, unless you choose **Run filters on the inbox now**.

Filters work **while Kinglet is running**. Your phone may show a message until then. "Trash" is the
Trash folder of the mail account, so everything filtered there is also in the Trash on your other
devices, and your provider empties it on its own schedule (30 days for Gmail).

## Keyboard

| Key | Action |
| --- | --- |
| Ctrl+N | New message |
| Ctrl+R, Ctrl+Shift+R, Ctrl+L | Reply, reply all, forward |
| F5 | Get messages |
| Up and Down, or B and F | Previous and next message |
| Shift with those, Ctrl+A | Select several, select all |
| Delete, A | Delete, archive |
| M, S | Read or unread, star |
| Ctrl+Q | Quit |

## Privacy and safety

- Passwords are kept in the **Windows Credential Manager**, never in a file.
- **Nothing is loaded from the internet** when you open a message. Pictures and tracking pixels
  stay out, and scripts are never run.
- A link whose text shows one address but leads to another **asks before opening**.
- Connections are encrypted and the certificate is checked. Kinglet refuses to send a password
  without encryption, except to a server on the same computer.
- To find your servers it asks [Mozilla's provider database](https://github.com/thunderbird/autoconfig)
  about the part after the @, never your full address. It contacts nothing else but your mail servers.
- Saved attachments carry the Windows mark for downloaded files, so its usual warnings still apply.

Settings are in `%APPDATA%\Kinglet`: accounts without passwords, filters, and how far the filters
got in each inbox. Your mail stays on the server, nothing is copied to disk.

To remove Kinglet, first remove your accounts in the **Accounts** menu, which also deletes their
passwords. Then delete the exe and that folder.

## Limits

- No reading offline and no search.
- No Outlook.com or Microsoft 365. Microsoft only accepts OAuth sign-in there.
- HTML mail is shown as text with headings, lists and links, without pictures or page layout.
- Messages are written as plain text.
- Alerts and filters stop when the program is closed. If no alert appears, check **Settings › System ›
  Notifications** in Windows.
- Version 0.1 was tested against a local mail server, see [Testing](docs/DEVELOPMENT.md#testing).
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
