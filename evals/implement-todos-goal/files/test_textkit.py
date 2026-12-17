import unittest

from textkit import mask_email, parse_duration, roman, slugify, table, wrap


class Slugify(unittest.TestCase):
    def test_basic(self):
        self.assertEqual(slugify("Hello, World!"), "hello-world")

    def test_runs_of_separators(self):
        self.assertEqual(slugify("  a -- b__c  "), "a-b-c")

    def test_digits(self):
        self.assertEqual(slugify("Top 10 Tips"), "top-10-tips")


class Wrap(unittest.TestCase):
    def test_greedy(self):
        self.assertEqual(wrap("the quick brown fox jumps", 10), ["the quick", "brown fox", "jumps"])

    def test_long_word(self):
        self.assertEqual(wrap("a extraordinarily b", 5), ["a", "extraordinarily", "b"])

    def test_empty(self):
        self.assertEqual(wrap("", 5), [])


class Roman(unittest.TestCase):
    def test_values(self):
        for n, r in [(1, "I"), (4, "IV"), (9, "IX"), (14, "XIV"), (40, "XL"), (90, "XC"), (400, "CD"),
                     (1994, "MCMXCIV"), (2026, "MMXXVI"), (3999, "MMMCMXCIX")]:
            self.assertEqual(roman(n), r)

    def test_range(self):
        for n in (0, 4000, -1):
            with self.assertRaises(ValueError):
                roman(n)


class ParseDuration(unittest.TestCase):
    def test_values(self):
        for text, secs in [("45s", 45), ("2h", 7200), ("1h30m", 5400), ("1h2m3s", 3723), ("90m", 5400)]:
            self.assertEqual(parse_duration(text), secs)

    def test_invalid(self):
        for text in ("", "1x", "30m1h", "1h1h", "h", "5"):
            with self.assertRaises(ValueError):
                parse_duration(text)


class MaskEmail(unittest.TestCase):
    def test_basic(self):
        self.assertEqual(mask_email("ada@example.com"), "a***@example.com")

    def test_invalid(self):
        for address in ("ada", "@example.com", "ada@", "a@b@c"):
            with self.assertRaises(ValueError):
                mask_email(address)


class Table(unittest.TestCase):
    def test_layout(self):
        self.assertEqual(
            table([["name", "qty"], ["bolts", "3"], ["nuts", "10"]]),
            "name  | qty\n"
            "-----------\n"
            "bolts | 3\n"
            "nuts  | 10",
        )


if __name__ == "__main__":
    unittest.main()
