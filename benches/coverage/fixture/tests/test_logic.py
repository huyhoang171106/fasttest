from src.logic import classify


def test_pass():
    assert classify(80) == "pass"


def test_borderline():
    assert classify(50) == "borderline"


def test_fail():
    assert classify(10) == "fail"
