import unittest

from shop.models import Invoice, Line
from shop.render import render_invoice
from shop.storage import from_json, to_json


def sample(**kw):
    return Invoice("A-1", "Ada", [Line("bolts", 3, 0.5), Line("nuts", 10, 0.1)], **kw)


class Currency(unittest.TestCase):
    def test_defaults_to_eur(self):
        self.assertEqual(sample().currency, "EUR")

    def test_total_line_shows_the_currency(self):
        self.assertTrue(render_invoice(sample(currency="USD")).endswith("Total: 2.50 USD"))

    def test_line_amounts_show_the_currency(self):
        self.assertIn("= 1.50 GBP", render_invoice(sample(currency="GBP")))

    def test_round_trips_through_json(self):
        self.assertEqual(from_json(to_json(sample(currency="CHF"))).currency, "CHF")

    def test_old_json_without_currency_loads_as_eur(self):
        text = '{"number": "A-0", "customer": "Bo", "lines": []}'
        self.assertEqual(from_json(text).currency, "EUR")


if __name__ == "__main__":
    unittest.main()
