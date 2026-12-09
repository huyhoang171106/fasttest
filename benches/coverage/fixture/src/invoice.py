"""Invoice helpers composed from the other modules."""

from src import calc, logic, textutil


def total(price, qty):
    return calc.mul(price, qty)


def greeting(name):
    return textutil.shout("hello " + name)


def label(score):
    return logic.classify(score)
