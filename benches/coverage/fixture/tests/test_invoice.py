from src.invoice import greeting, label, total


def test_total():
    assert total(3, 4) == 12


def test_greeting():
    assert greeting("bob") == "HELLO BOB!"


def test_label():
    assert label(90) == "pass"
