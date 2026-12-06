"""Python handles CSV input, presentation, and the configurable pricing policy."""
import csv
from pathlib import Path


def read_orders():
    # Resolve relative to this module, so both entry points work from any cwd.
    with Path(__file__).with_name("orders.csv").open(
        encoding="utf-8", newline=""
    ) as stream:
        return [
            {
                "product": row["product"],
                "quantity": int(row["quantity"]),
                "unit_price_cents": int(row["unit_price_cents"]),
            }
            for row in csv.DictReader(stream)
        ]


def bulk_discount(order, subtotal_cents):
    """Orders with at least two units receive 10% off; round down to cents."""
    if order["quantity"] >= 2:
        return subtotal_cents * 90 // 100
    return subtotal_cents


def print_receipt(orders, total_cents):
    print("Mixed Optive + Python checkout")
    for order in orders:
        print(f"  {order['product']} x {order['quantity']}")
    print(f"Total: {total_cents // 100}.{total_cents % 100:02d}", flush=True)
