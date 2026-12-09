from src.textutil import shout, title, whisper


def test_shout():
    assert shout("hi") == "HI!"


def test_whisper():
    assert whisper("HI") == "hi"


def test_title():
    assert title("hi there") == "Hi There"
