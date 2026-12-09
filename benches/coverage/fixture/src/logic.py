"""Pass/fail classification."""

PASS_MARK = 80


def classify(score):
    if score >= PASS_MARK:
        return "pass"
    if score >= 50:
        return "borderline"
    return "fail"
