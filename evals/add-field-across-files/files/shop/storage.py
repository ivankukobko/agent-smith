"""Saving invoices as JSON."""

import json

from shop.models import Invoice, Line


def to_json(invoice: Invoice) -> str:
    return json.dumps({
        "number": invoice.number,
        "customer": invoice.customer,
        "lines": [
            {"description": l.description, "quantity": l.quantity, "unit_price": l.unit_price}
            for l in invoice.lines
        ],
    })


def from_json(text: str) -> Invoice:
    data = json.loads(text)
    return Invoice(
        number=data["number"],
        customer=data["customer"],
        lines=[Line(**l) for l in data["lines"]],
    )
