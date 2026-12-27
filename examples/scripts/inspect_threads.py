"""Diagnostic script: dump active threads and stack traces."""
import sys, threading, traceback

frames = sys._current_frames()
threads = {t.ident: t for t in threading.enumerate()}
for tid, frame in frames.items():
    t = threads.get(tid)
    print(f"Thread {tid} ({t.name if t else 'unregistered'}):")
    print("".join(traceback.format_stack(frame)))
