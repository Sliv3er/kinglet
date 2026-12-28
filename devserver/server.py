"""Local mail server for development. Two IMAP mailboxes and one SMTP server.

  sara@example.test  IMAP 127.0.0.1:1143
  nour@example.test  IMAP 127.0.0.1:1144
  SMTP 127.0.0.1:1025 (delivers to those two mailboxes)

Every login uses the password "demopass". Everything lives in memory.
"""
import math
import struct
import zlib
import asyncio, email.utils, imaplib, os, subprocess, sys, threading, time
from datetime import datetime, timedelta, timezone
from email.message import EmailMessage
from aiosmtpd.controller import Controller
from aiosmtpd.smtp import AuthResult

HERE = os.path.dirname(os.path.abspath(__file__))
# pymap installs Unix signal handlers, which Windows event loops do not have.
PYMAP = ("import asyncio, sys; asyncio.AbstractEventLoop.add_signal_handler = lambda *a: None; "
         "from pymap.main import main; sys.exit(main())")
PASSWORD = "demopass"
stop = threading.Event()
BOXES = {"sara@example.test": 1143, "nour@example.test": 1144}


def connect(user):
    m = imaplib.IMAP4("127.0.0.1", BOXES[user])
    m.login(user, PASSWORD)
    return m


def deliver(user, raw, when=None, flags="", box="INBOX"):
    m = connect(user)
    stamp = imaplib.Time2Internaldate(when or datetime.now(timezone.utc))
    typ, data = m.append(box, flags, stamp, raw)
    m.logout()
    if typ != "OK":
        raise RuntimeError(data)


class Handler:
    async def handle_DATA(self, server, session, envelope):
        for rcpt in envelope.rcpt_tos:
            if rcpt.lower() in BOXES:
                await asyncio.to_thread(deliver, rcpt.lower(), envelope.content)
        print("delivered to", envelope.rcpt_tos, flush=True)
        return "250 OK"


def auth(server, session, envelope, mechanism, data):
    ok = getattr(data, "password", b"") == PASSWORD.encode()
    return AuthResult(success=ok, handled=ok)


def message(frm, to, subject, text, html=None, files=(), when=None, extra=()):
    m = EmailMessage()
    m["From"], m["To"], m["Subject"] = frm, to, subject
    m["Date"] = email.utils.format_datetime(when or datetime.now(timezone.utc))
    m["Message-ID"] = email.utils.make_msgid(domain="example.test")
    for k, v in extra:
        m[k] = v
    m.set_content(text)
    if html:
        m.add_alternative(html, subtype="html")
        if "cid:logo@" in html:
            m.get_payload()[1].add_related(logo(), "image", "png", cid="<logo@example.test>")
    for name, kind, data in files:
        main, sub = kind.split("/")
        m.add_attachment(data, maintype=main, subtype=sub, filename=name)
    return m.as_bytes()


INVOICE_HTML = """<html><head><meta http-equiv="refresh" content="1;url=https://example.test/opened-by-itself">
<style>h1{font-size:22px;margin:0;color:#ffffff} td{font-family:Georgia,serif;font-size:15px} li{margin:6px 0}</style></head>
<body style="background:#e9eef2;margin:0;padding:24px"><script>document.body.innerHTML = "a script ran"</script>
<table width="560" align="center" cellpadding="24" cellspacing="0" style="background:#ffffff">
<tr><td style="background:#0f5c4a"><img src="cid:logo@example.test" width="48" height="48"><h1>Your invoice for December</h1></td></tr>
<tr><td><p>Hello Sara,</p><p>The invoice for <b>December 2026</b> is ready. The total is <b>48.900 DT</b>,
due on <i>10 January 2027</i>.</p>
<p><a href="https://example.test/invoices/2026-12?user=1&amp;ref=mail_9" style="background:#e07a1f;color:#ffffff;padding:10px 18px;text-decoration:none">Open the invoice</a></p>
<ul><li>Fibre 100 Mb/s: 39.900 DT</li><li>Fixed line: 9.000 DT</li></ul>
<img src="https://tracker.example.test/open.gif?id=42" width="1" height="1">
<p>Questions? <a href="mailto:help@example.test">help@example.test</a></p></td></tr></table></body></html>"""


def logo():
    """A white ring on orange, 48 x 48, written without a picture library."""
    rows = b""
    for y in range(48):
        rows += b"\0"
        for x in range(48):
            ring = 11 < math.hypot(x - 23.5, y - 23.5) < 17
            rows += bytes((255, 255, 255) if ring else (224, 122, 31))
    chunk = lambda kind, data: struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data))
    head = struct.pack(">IIBBBBB", 48, 48, 8, 2, 0, 0, 0)
    return b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", head) + chunk(b"IDAT", zlib.compress(rows)) + chunk(b"IEND", b"")


def seed():
    now = datetime.now(timezone.utc)
    sara, nour = "Sara Mansour <sara@example.test>", "Nour Trabelsi <nour@example.test>"
    ago = lambda **k: now - timedelta(**k)
    for user in BOXES:
        m = connect(user)
        for box in ("Drafts", "Sent", "Trash", "Archive", "Work", "Work/Invoices", "Re&AOc-us"):
            m.create(box)
        m.logout()
    s = "sara@example.test"
    # Enough old mail to need a second page.
    people = [("Amine Gharbi", "amine"), ("Leila Haddad", "leila"), ("Mehdi Jaziri", "mehdi")]
    topics = ["Meeting room for Thursday", "Notes from the call", "Photos from the weekend",
              "Train times", "Question about the lab", "Draft of chapter 2", "Keys for the office"]
    m = connect(s)
    for i in range(130):
        name, box = people[i % 3]
        when = now - timedelta(days=140 - i)
        raw = message(f"{name} <{box}@example.test>", sara, topics[i % 7],
                      f"Hi Sara,\n\nThis is about: {topics[i % 7].lower()}.\n\n{name.split()[0]}\n", when=when)
        m.append("INBOX", "(\\Seen)", imaplib.Time2Internaldate(when), raw)
    m.logout()
    deliver(s, message("Tunisie Fibre <billing@example.test>", sara, "Your invoice for December",
            "Plain version of the invoice.", INVOICE_HTML, when=ago(days=2)), ago(days=2))
    deliver(s, message("Élodie Mercier <elodie@example.test>", f"{sara}, {nour}",
            "Réunion déplacée à jeudi – salle n° 4",
            "Bonjour Sara,\n\nLa réunion est déplacée à jeudi, 14 h 30.\nLe plan est en pièce jointe : https://example.test/plan_v2\n\nÀ bientôt,\nÉlodie\n",
            files=[("Plan d'accès – été.txt", "text/plain", "Salle n° 4, 2e étage\n".encode()),
                   ("photo.png", "image/png", b"\x89PNG\r\n\x1a\n" + bytes(48000))],
            when=ago(hours=26)), ago(hours=26))
    deliver(s, message(nour, sara, "Re: Lunch on Friday?",
            "Friday works. 12:30 at the usual place?\n\nOn Tue, Sara Mansour wrote:\n> Are you free for lunch on Friday?\n> I can book a table.\n",
            when=ago(hours=3)), ago(hours=3), "(\\Flagged)")
    n = "nour@example.test"
    deliver(n, message(sara, nour, "Lunch on Friday?", "Are you free for lunch on Friday?\nI can book a table.\n",
            when=ago(hours=5)), ago(hours=5), "(\\Seen)")
    deliver(n, message("Library <library@example.test>", nour, "Two books are due on Monday",
            "", "<p>Please return <b>two books</b> by Monday.</p><script>alert(1)</script>", when=ago(hours=1)), ago(hours=1))


def seed_big():
    """A mailbox as people have it: 40 folders and 1500 more messages, a few of them large."""
    now, sara = datetime.now(timezone.utc), "Sara Mansour <sara@example.test>"
    filler = "<p style='margin:0 0 12px'>" + "Lorem ipsum dolor sit amet. " * 40 + "</p>"
    m = connect("sara@example.test")
    for i in range(1500):
        when = now - timedelta(days=200, minutes=i)
        html = f"<html><body><h1>News {i}</h1>{filler * 25}</body></html>" if i % 3 == 0 else None
        files = [("scan.pdf", "application/pdf", os.urandom(1_500_000))] if i % 500 == 1 else ()
        m.append("INBOX", "(\\Seen)", imaplib.Time2Internaldate(when),
                 message(f"Sender {i % 60} <s{i % 60}@example.test>", sara, f"Older message {i}", "Text.\n", html, files, when=when))
    for f in range(40):
        m.create(f"Client{f:02}")
        for i in range(15):
            when = now - timedelta(days=f, hours=i)
            m.append(f"Client{f:02}", "", imaplib.Time2Internaldate(when),
                     message(f"Client {f} <c{f}@example.test>", sara, f"Order {f}-{i}", "Hello.\n", when=when))
    m.logout()


def main():
    if "--until-stdin-closes" in sys.argv:
        # Tests hold our input open: when they end, even by a crash, everything stops.
        threading.Thread(target=lambda: (sys.stdin.read(), stop.set()), daemon=True).start()
    procs = [subprocess.Popen([sys.executable, "-c", PYMAP, "--host", "127.0.0.1", "--port", str(port), "--no-tls", "dict",
                               "--demo-user", user, "--demo-password", PASSWORD], stdin=subprocess.DEVNULL)
             for user, port in BOXES.items()]
    smtp = Controller(Handler(), hostname="127.0.0.1", port=1025, authenticator=auth,
                      auth_require_tls=False, decode_data=False)
    try:
        for _ in range(60):
            try:
                for user in BOXES:
                    connect(user).logout()
                break
            except OSError:
                time.sleep(0.25)
        if "--slow" in sys.argv:
            seed_big()
        seed()
        smtp.start()
        if "--slow" in sys.argv:
            procs.append(subprocess.Popen([sys.executable, os.path.join(HERE, "slow.py")], stdin=subprocess.DEVNULL))
            time.sleep(1)
        print("ready", flush=True)
        while all(p.poll() is None for p in procs) and not stop.is_set():
            time.sleep(0.5)
    finally:
        for p in procs:
            p.kill()


if __name__ == "__main__":
    main()
