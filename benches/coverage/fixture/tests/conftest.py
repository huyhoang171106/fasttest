"""Shared test configuration (classifier forces Full on changes)."""

import pytest


@pytest.fixture
def sample_scores():
    return [10, 50, 80]
