import pytest


def test_passes_one():
    assert 1 + 1 == 2


def test_passes_two():
    assert "a".upper() == "A"


@pytest.mark.skip(reason="not today")
def test_skipped_one():
    assert False
