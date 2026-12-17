"""Plain-text invoices."""

from shop.models import Invoice


def render_invoice(invoice: Invoice) -> str:
    rows = [f"Invoice {invoice.number} for {invoice.customer}"]
    for line in invoice.lines:
        rows.append(f"  {line.quantity} x {line.description} @ {line.unit_price:.2f} = {line.amount():.2f}")
    rows.append(f"Total: {invoice.total():.2f}")
    return "\n".join(rows)
