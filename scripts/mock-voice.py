#!/usr/bin/env python3
"""A stand-in for the chat-voice helper, for tests and UI work without a microphone.

Usage: mock-voice.py SCENARIO   (basic, silent, mic_denied, hang, crash, preparing)
       mock-voice.py --probe | --probe-unavailable
Prints one JSON object per line. Waits for "stop" on stdin; exits on stdin EOF.
"""
import json
import sys
import time


def emit(**event):
    print(json.dumps(event), flush=True)


def wait_for_stop():
    """Returns True on a stop line, False when stdin closes first."""
    for line in sys.stdin:
        if line.strip() == "stop":
            return True
    return False


def levels():
    for level in (0.2, 0.5, 0.3):
        emit(type="level", value=level)


def basic():
    emit(type="ready")
    levels()
    emit(type="volatile", text="run the")
    emit(type="final", text="Run the tests")
    emit(type="volatile", text="for the")
    if wait_for_stop():
        emit(type="final", text="for the handoff module.")
        emit(type="done")


def main():
    scenario = sys.argv[1] if len(sys.argv) > 1 else "basic"
    if scenario == "--probe":
        emit(available=True)
    elif scenario == "--probe-unavailable":
        emit(available=False, reason="test")
    elif scenario == "basic":
        basic()
    elif scenario == "silent":
        emit(type="ready")
        levels()
        if wait_for_stop():
            emit(type="done")
    elif scenario == "mic_denied":
        emit(type="error", code="mic_denied", message="Microphone access denied")
        sys.exit(1)
    elif scenario == "hang":
        emit(type="ready")
        emit(type="final", text="Hello")
        time.sleep(60)
    elif scenario == "crash":
        emit(type="ready")
        emit(type="final", text="Hello")
        sys.exit(3)
    elif scenario == "preparing":
        # Speech is not ready before "stop"; the real helper reads it only after "ready".
        emit(type="preparing", progress=0.5)
        if wait_for_stop():
            emit(type="ready")
            emit(type="done")


main()
