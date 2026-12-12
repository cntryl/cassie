"""Sales line facts joined to calendar, region and product dimensions."""

from __future__ import annotations

from collections import Counter
from datetime import date, timedelta
from random import Random

from .model import Query, Table, Workload

YEAR = 2025
REGIONS = tuple(
    enumerate(
        ("Central", "Great Lakes", "Mid-Atlantic", "Northeast", "Northwest", "Plains", "Southeast", "Southwest"),
        start=1,
    )
)
PRODUCTS = tuple(
    (product_id, f"sku-{product_id:04d}", category, 750 + 95 * product_id)
    for product_id, category in enumerate(
        (
            category
            for category in ("Accessories", "Electronics", "Home", "Office", "Outdoor", "Tools")
            for _ in range(20)
        ),
        start=1,
    )
)


def _day_key(day: date) -> int:
    return day.year * 10_000 + day.month * 100 + day.day


def build(scale: int, seed: int) -> Workload:
    rng = Random(seed)
    first_day = date(YEAR, 1, 1)
    day_count = (date(YEAR + 1, 1, 1) - first_day).days
    days = tuple(first_day + timedelta(days=offset) for offset in range(day_count))
    calendar = tuple((_day_key(day), day.isoformat(), day.year * 100 + day.month) for day in days)
    guaranteed_monthly_sales = tuple(
        (date(YEAR, month, 15), region_id)
        for month in range(1, 13)
        for region_id, _ in REGIONS
    )

    quarter_net: Counter[str] = Counter()
    quarter_lines: Counter[str] = Counter()
    monthly_net: Counter[int] = Counter()
    category_net: Counter[str] = Counter()
    category_units: Counter[str] = Counter()
    facts = []
    for line_id in range(1, 12_000 * scale + 1):
        if line_id <= len(guaranteed_monthly_sales):
            day, region_id = guaranteed_monthly_sales[line_id - 1]
        else:
            day = rng.choice(days)
            region_id = rng.randint(1, len(REGIONS))
        product_id, _, category, unit_price = rng.choice(PRODUCTS)
        units = rng.randint(1, 8 if day.month >= 11 else 5)
        gross_cents = units * unit_price
        discount_cents = (gross_cents * rng.choice((0, 0, 5, 10, 20))) // 100
        net_cents = gross_cents - discount_cents
        channel = rng.choice(("web", "store", "reseller"))
        facts.append(
            (
                line_id, _day_key(day), region_id, product_id, units,
                gross_cents, discount_cents, net_cents, channel,
            )
        )

        if region_id == 1:
            monthly_net[day.year * 100 + day.month] += net_cents
        if 4 <= day.month <= 6:
            region = REGIONS[region_id - 1][1]
            quarter_net[region] += net_cents
            quarter_lines[region] += 1
            if region_id == 1:
                category_net[category] += net_cents
                category_units[category] += units

    quarter_totals = (sum(quarter_net.values()), sum(quarter_lines.values()))
    rollup = tuple(
        (region, 0, quarter_net[region], quarter_lines[region])
        for region in sorted(quarter_net)
    ) + ((None, 1, *quarter_totals),)
    monthly_trend = tuple(
        (month, monthly_net[month], monthly_net.get(month - 1))
        for month in sorted(monthly_net)
    )
    category_detail = tuple(
        (category, category_net[category], category_units[category])
        for category in sorted(category_net)
    )

    return Workload(
        name="sales",
        tables=(
            Table(
                "sales_calendar",
                "day_id INTEGER PRIMARY KEY, sale_date DATE NOT NULL, month_id INTEGER NOT NULL",
                calendar,
            ),
            Table(
                "sales_regions",
                "id INTEGER PRIMARY KEY, name TEXT NOT NULL",
                REGIONS,
            ),
            Table(
                "sales_products",
                """
                id INTEGER PRIMARY KEY, sku TEXT NOT NULL,
                category TEXT NOT NULL, list_cents INTEGER NOT NULL
                """,
                PRODUCTS,
            ),
            Table(
                "sales_line",
                """
                id INTEGER PRIMARY KEY,
                day_id INTEGER NOT NULL REFERENCES sales_calendar(day_id),
                region_id INTEGER NOT NULL REFERENCES sales_regions(id),
                product_id INTEGER NOT NULL REFERENCES sales_products(id),
                units INTEGER NOT NULL,
                gross_cents INTEGER NOT NULL,
                discount_cents INTEGER NOT NULL,
                net_cents INTEGER NOT NULL,
                channel TEXT NOT NULL
                """,
                tuple(facts),
                ("CREATE INDEX sales_line_region_day_idx ON sales_line (region_id, day_id)",),
                columnar=True,
            ),
        ),
        queries=(
            Query(
                "regional_quarter_rollup",
                f"""
                SELECT r.name, GROUPING(r.name) AS is_total, SUM(s.net_cents), COUNT(*)
                FROM sales_line AS s
                JOIN sales_calendar AS d ON d.day_id = s.day_id
                JOIN sales_regions AS r ON r.id = s.region_id
                WHERE d.month_id BETWEEN {YEAR * 100 + 4} AND {YEAR * 100 + 6}
                GROUP BY ROLLUP(r.name)
                ORDER BY 2, 1 NULLS LAST
                """,
                rollup,
            ),
            Query(
                "monthly_sales_trend",
                """
                WITH monthly AS (
                    SELECT d.month_id, SUM(s.net_cents) AS net_cents
                    FROM sales_line AS s
                    JOIN sales_calendar AS d ON d.day_id = s.day_id
                    WHERE s.region_id = 1
                    GROUP BY d.month_id
                )
                SELECT month_id, net_cents, LAG(net_cents) OVER (ORDER BY month_id)
                FROM monthly
                ORDER BY month_id
                """,
                monthly_trend,
            ),
            Query(
                "regional_category_sales",
                f"""
                SELECT p.category, SUM(s.net_cents), SUM(s.units)
                FROM sales_line AS s
                JOIN sales_products AS p ON p.id = s.product_id
                WHERE s.region_id = 1
                    AND s.day_id BETWEEN {YEAR * 10_000 + 401} AND {YEAR * 10_000 + 630}
                GROUP BY p.category
                ORDER BY p.category
                """,
                category_detail,
            ),
            Query(
                "quarter_fact_scan",
                f"""
                SELECT SUM(net_cents), COUNT(*)
                FROM sales_line
                WHERE day_id BETWEEN {YEAR * 10_000 + 401} AND {YEAR * 10_000 + 630}
                """,
                (quarter_totals,),
            ),
        ),
    )
