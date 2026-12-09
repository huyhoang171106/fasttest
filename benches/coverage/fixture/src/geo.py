"""Geometry helpers."""

import math


def area_circle(r):
    return math.pi * r * r


def area_square(s):
    return s * s


def hypot(a, b):
    return math.sqrt(a * a + b * b)
