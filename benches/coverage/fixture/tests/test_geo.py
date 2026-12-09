import math

from src.geo import area_circle, area_square, hypot


def test_area_circle():
    assert area_circle(1) == math.pi


def test_area_square():
    assert area_square(3) == 9


def test_hypot():
    assert hypot(3, 4) == 5.0
