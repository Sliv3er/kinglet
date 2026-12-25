"""Puts one new message in a mailbox of the running test server: deliver.py [sara|nour] [subject]"""
import sys
import server

who = (sys.argv[1] if len(sys.argv) > 1 else "sara") + "@example.test"
subject = sys.argv[2] if len(sys.argv) > 2 else "A new message"
server.deliver(who, server.message("Amine Gharbi <amine@example.test>", who, subject, "This one just arrived.\n"))
