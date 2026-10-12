"""Original BA08 conditional reference, not an operational model selection.

USGS nshmp-haz 35e140b8eb665e35d373dbd4a96d2204ce7f2592 supplies public-domain
coefficient values. Component is whole-event GMRotI50; magnitude is explicitly
Mw, Rjb is rupture-projection distance and Vs30 is an explicit conditional input.
Total source/site/applicability uncertainty is unknown. No ML/Mlr conversion.
"""

from __future__ import annotations

import math
from dataclasses import dataclass

_COEFFICIENTS: dict[str, tuple[float, ...]] = {
    "PGV": (
        -0.6,
        -0.5,
        -0.06,
        -0.8737,
        0.1006,
        -0.00334,
        5.0012,
        5.0473,
        4.6319,
        5.0821,
        0.18322,
        -0.12736,
        0.0,
        2.54,
        8.5,
        0.5,
        0.286,
        0.576,
        0.256,
        0.56,
    ),
    "PGA": (
        -0.36,
        -0.64,
        -0.14,
        -0.6605,
        0.1197,
        -0.01151,
        -0.53804,
        -0.5035,
        -0.75472,
        -0.5097,
        0.28805,
        -0.10164,
        0.0,
        1.35,
        6.75,
        0.502,
        0.265,
        0.566,
        0.26,
        0.564,
    ),
    "0.01": (
        -0.36,
        -0.64,
        -0.14,
        -0.6622,
        0.12,
        -0.01151,
        -0.52883,
        -0.49429,
        -0.74551,
        -0.49966,
        0.28897,
        -0.10019,
        0.0,
        1.35,
        6.75,
        0.502,
        0.267,
        0.569,
        0.262,
        0.566,
    ),
    "0.02": (
        -0.34,
        -0.63,
        -0.12,
        -0.666,
        0.1228,
        -0.01151,
        -0.52192,
        -0.48508,
        -0.73906,
        -0.48895,
        0.25144,
        -0.11006,
        0.0,
        1.35,
        6.75,
        0.502,
        0.267,
        0.569,
        0.262,
        0.566,
    ),
    "0.03": (
        -0.33,
        -0.62,
        -0.11,
        -0.6901,
        0.1283,
        -0.01151,
        -0.45285,
        -0.41831,
        -0.66722,
        -0.42229,
        0.17976,
        -0.12858,
        0.0,
        1.35,
        6.75,
        0.507,
        0.276,
        0.578,
        0.274,
        0.576,
    ),
    "0.05": (
        -0.29,
        -0.64,
        -0.11,
        -0.717,
        0.1317,
        -0.01151,
        -0.28476,
        -0.25022,
        -0.48462,
        -0.26092,
        0.06369,
        -0.15752,
        0.0,
        1.35,
        6.75,
        0.516,
        0.286,
        0.589,
        0.286,
        0.589,
    ),
    "0.075": (
        -0.23,
        -0.64,
        -0.11,
        -0.7205,
        0.1237,
        -0.01151,
        0.00767,
        0.04912,
        -0.20578,
        0.02706,
        0.0117,
        -0.17051,
        0.0,
        1.55,
        6.75,
        0.513,
        0.322,
        0.606,
        0.32,
        0.606,
    ),
    "0.1": (
        -0.25,
        -0.6,
        -0.13,
        -0.7081,
        0.1117,
        -0.01151,
        0.20109,
        0.23102,
        0.03058,
        0.22193,
        0.04697,
        -0.15948,
        0.0,
        1.68,
        6.75,
        0.52,
        0.313,
        0.608,
        0.318,
        0.608,
    ),
    "0.15": (
        -0.28,
        -0.53,
        -0.18,
        -0.6961,
        0.09884,
        -0.01113,
        0.46128,
        0.48661,
        0.30185,
        0.49328,
        0.1799,
        -0.14539,
        0.0,
        1.86,
        6.75,
        0.518,
        0.288,
        0.592,
        0.29,
        0.594,
    ),
    "0.2": (
        -0.31,
        -0.52,
        -0.19,
        -0.583,
        0.04273,
        -0.00952,
        0.5718,
        0.59253,
        0.4086,
        0.61472,
        0.52729,
        -0.12964,
        0.00102,
        1.98,
        6.75,
        0.523,
        0.283,
        0.596,
        0.288,
        0.596,
    ),
    "0.25": (
        -0.39,
        -0.52,
        -0.16,
        -0.5726,
        0.02977,
        -0.00837,
        0.51884,
        0.53496,
        0.3388,
        0.57747,
        0.6088,
        -0.13843,
        0.08607,
        2.07,
        6.75,
        0.527,
        0.267,
        0.592,
        0.267,
        0.592,
    ),
    "0.3": (
        -0.44,
        -0.52,
        -0.14,
        -0.5543,
        0.01955,
        -0.0075,
        0.43825,
        0.44516,
        0.25356,
        0.5199,
        0.64472,
        -0.15694,
        0.10601,
        2.14,
        6.75,
        0.546,
        0.272,
        0.608,
        0.269,
        0.608,
    ),
    "0.4": (
        -0.5,
        -0.51,
        -0.1,
        -0.6443,
        0.04394,
        -0.00626,
        0.3922,
        0.40602,
        0.21398,
        0.4608,
        0.7861,
        -0.07843,
        0.02262,
        2.24,
        6.75,
        0.541,
        0.267,
        0.603,
        0.267,
        0.603,
    ),
    "0.5": (
        -0.6,
        -0.5,
        -0.06,
        -0.6914,
        0.0608,
        -0.0054,
        0.18957,
        0.19878,
        0.00967,
        0.26337,
        0.76837,
        -0.09054,
        0.0,
        2.32,
        6.75,
        0.555,
        0.265,
        0.615,
        0.265,
        0.615,
    ),
    "0.75": (
        -0.69,
        -0.47,
        0.0,
        -0.7408,
        0.07518,
        -0.00409,
        -0.21338,
        -0.19496,
        -0.49176,
        -0.10813,
        0.75179,
        -0.14053,
        0.10302,
        2.46,
        6.75,
        0.571,
        0.311,
        0.649,
        0.299,
        0.645,
    ),
    "1": (
        -0.7,
        -0.44,
        0.0,
        -0.8183,
        0.1027,
        -0.00334,
        -0.46896,
        -0.43443,
        -0.78465,
        -0.3933,
        0.6788,
        -0.18257,
        0.05393,
        2.54,
        6.75,
        0.573,
        0.318,
        0.654,
        0.302,
        0.647,
    ),
    "1.5": (
        -0.72,
        -0.4,
        0.0,
        -0.8303,
        0.09793,
        -0.00255,
        -0.86271,
        -0.79593,
        -1.209,
        -0.88085,
        0.70689,
        -0.2595,
        0.19082,
        2.66,
        6.75,
        0.566,
        0.382,
        0.684,
        0.373,
        0.679,
    ),
    "2": (
        -0.73,
        -0.38,
        0.0,
        -0.8285,
        0.09432,
        -0.00217,
        -1.2265,
        -1.1551,
        -1.577,
        -1.2767,
        0.77989,
        -0.29657,
        0.29888,
        2.73,
        6.75,
        0.58,
        0.398,
        0.702,
        0.389,
        0.7,
    ),
    "3": (
        -0.74,
        -0.34,
        0.0,
        -0.7844,
        0.07282,
        -0.00191,
        -1.8298,
        -1.7469,
        -2.2258,
        -1.9181,
        0.77966,
        -0.45384,
        0.67466,
        2.83,
        6.75,
        0.566,
        0.41,
        0.7,
        0.401,
        0.695,
    ),
    "4": (
        -0.75,
        -0.31,
        0.0,
        -0.6854,
        0.03758,
        -0.00191,
        -2.2466,
        -2.1591,
        -2.5823,
        -2.3817,
        1.2496,
        -0.35874,
        0.79508,
        2.89,
        6.75,
        0.583,
        0.394,
        0.702,
        0.385,
        0.698,
    ),
    "5": (
        -0.75,
        -0.291,
        0.0,
        -0.5096,
        -0.02391,
        -0.00191,
        -1.2841,
        -1.2127,
        -1.509,
        -1.4109,
        0.14271,
        -0.39006,
        0.0,
        2.93,
        8.5,
        0.601,
        0.414,
        0.73,
        0.437,
        0.744,
    ),
    "7.5": (
        -0.692,
        -0.247,
        0.0,
        -0.3724,
        -0.06568,
        -0.00191,
        -1.4314,
        -1.3163,
        -1.8102,
        -1.5922,
        0.52407,
        -0.37578,
        0.0,
        3.0,
        8.5,
        0.626,
        0.465,
        0.781,
        0.477,
        0.787,
    ),
    "10": (
        -0.65,
        -0.215,
        0.0,
        -0.09824,
        -0.138,
        -0.00191,
        -2.1545,
        -2.1614,
        -2.5332,
        -2.1463,
        0.40387,
        -0.48492,
        0.0,
        3.04,
        8.5,
        0.645,
        0.355,
        0.735,
        0.477,
        0.801,
    ),
}


@dataclass(frozen=True)
class Ba08Prediction:
    """Conditional median and published rounded aleatory components."""

    median_si: float
    ln_median_native: float
    within_event_sigma_ln: float
    between_event_sigma_ln: float
    model_aleatory_sigma_ln: float
    reference_rock_pga_g: float
    total_sigma_ln: None = None


def ba08_prediction(
    *,
    magnitude: float,
    magnitude_scale: str,
    rjb_km: float,
    vs30_mps: float,
    fault_style: str,
    region: str,
    measure: str,
    period_s: float | None = None,
) -> Ba08Prediction:
    """Calculate the original 2008 equation only within its declared scope."""
    if (
        magnitude_scale != "Mw"
        or region != "western_north_america_active_shallow_crust"
        or not 5 <= magnitude <= 8
        or not 0 <= rjb_km < 200
        or not 180 <= vs30_mps < 1300
        or not all(math.isfinite(x) for x in (magnitude, rjb_km, vs30_mps))
        or fault_style not in ("unspecified", "strike_slip", "normal", "reverse")
    ):
        message = (
            "BA08 requires explicit Mw, WNA active crust, Rjb, Vs30 and fault style"
        )
        raise ValueError(message)
    if measure == "SA" and period_s is not None:
        candidates = [
            (float(k), v) for k, v in _COEFFICIENTS.items() if k not in ("PGA", "PGV")
        ]
        coefficient = next((v for p, v in candidates if p == period_s), None)
    elif measure in ("PGA", "PGV") and period_s is None:
        coefficient = _COEFFICIENTS[measure]
    else:
        coefficient = None
    if coefficient is None:
        message = "unsupported BA08 measure or period; no interpolation"
        raise ValueError(message)

    def source_path(c: tuple[float, ...]) -> float:
        style_index = {"unspecified": 6, "strike_slip": 7, "normal": 8, "reverse": 9}[
            fault_style
        ]
        delta = magnitude - c[14]
        source = c[style_index] + (
            c[10] * delta + c[11] * delta**2 if delta <= 0 else c[12] * delta
        )
        distance = math.sqrt(rjb_km**2 + c[13] ** 2)
        path = (c[3] + c[4] * (magnitude - 4.5)) * math.log(distance) + c[5] * (
            distance - 1
        )
        return source + path

    reference_pga = math.exp(source_path(_COEFFICIENTS["PGA"]))
    c = coefficient
    linear = c[0] * math.log(vs30_mps / 760)
    if vs30_mps <= 180:
        slope = c[1]
    elif vs30_mps <= 300:
        slope = c[2] + (c[1] - c[2]) * math.log(vs30_mps / 300) / math.log(180 / 300)
    elif vs30_mps < 760:
        slope = c[2] * math.log(vs30_mps / 760) / math.log(300 / 760)
    else:
        slope = 0.0
    if reference_pga <= 0.03:
        nonlinear = slope * math.log(0.06 / 0.1)
    elif reference_pga >= 0.09:
        nonlinear = slope * math.log(reference_pga / 0.1)
    else:
        width = math.log(0.09 / 0.03)
        rise = slope * math.log(0.09 / 0.06)
        quadratic = (3 * rise - slope * width) / width**2
        cubic = (slope * width - 2 * rise) / width**3
        position = math.log(reference_pga / 0.03)
        nonlinear = (
            slope * math.log(0.06 / 0.1) + quadratic * position**2 + cubic * position**3
        )
    logarithm = source_path(c) + linear + nonlinear
    unspecified = fault_style == "unspecified"
    return Ba08Prediction(
        median_si=math.exp(logarithm) * (0.01 if measure == "PGV" else 9.80665),
        ln_median_native=logarithm,
        within_event_sigma_ln=c[15],
        between_event_sigma_ln=c[16 if unspecified else 18],
        model_aleatory_sigma_ln=c[17 if unspecified else 19],
        reference_rock_pga_g=reference_pga,
    )
