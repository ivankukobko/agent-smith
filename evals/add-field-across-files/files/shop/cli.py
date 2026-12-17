"""`python3 -m shop.cli NUMBER CUSTOMER DESC:QTY:PRICE...` prints an invoice."""

import sys

from shop.models import Invoice, Line
from shop.render import render_invoice


def parse_line(arg: str) -> Line:
    description, quantity, price = arg.split(":")
    return Line(description, int(quantity), float(price))


def main(argv: list[str]) -> int:
    number, customer, *lines = argv
    invoice = Invoice(number, customer, [parse_line(a) for a in lines])
    print(render_invoice(invoice))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
