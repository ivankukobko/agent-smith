"""Small text utilities. Each function marked TODO raises NotImplementedError until it is written; the
docstrings and test_textkit.py say what it must do."""


def slugify(title: str) -> str:
    """Lowercase, words joined by single hyphens; anything that isn't a letter or digit separates words.
    "Hello, World!" -> "hello-world"."""
    raise NotImplementedError  # TODO


def wrap(text: str, width: int) -> list[str]:
    """Greedy word wrap: lines of at most `width` characters, splitting only at spaces. A word longer than
    `width` gets a line of its own."""
    raise NotImplementedError  # TODO


def roman(n: int) -> str:
    """1..3999 as a Roman numeral, with subtractive forms (4 -> "IV", 1994 -> "MCMXCIV"). ValueError
    outside that range."""
    raise NotImplementedError  # TODO


def parse_duration(text: str) -> int:
    """Seconds in a duration like "1h30m", "45s", "2h", "1h2m3s". Units h, m, s, each at most once, in
    that order. ValueError for anything else, including an empty string."""
    raise NotImplementedError  # TODO


def mask_email(address: str) -> str:
    """The first letter of the local part, then "***", then the domain: "ada@example.com" ->
    "a***@example.com". ValueError if there isn't exactly one "@" with text on both sides."""
    raise NotImplementedError  # TODO


def table(rows: list[list[str]]) -> str:
    """A plain-text table: columns padded with spaces to the widest cell, separated by " | ", a line of
    dashes (matching the full width) under the first row, no trailing spaces. Rows have equal length."""
    raise NotImplementedError  # TODO
