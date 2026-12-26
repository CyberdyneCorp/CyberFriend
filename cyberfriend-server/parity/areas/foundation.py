from chatmemory.app import language, windowing
from chatmemory.domain import chain, currency

FUNCTIONS = {
    "approximate_tokens": windowing.approximate_tokens,
    "currency_code": currency.currency_code,
    "detect": lambda text: language.detect(text).value,
    "find_addresses": lambda text: list(chain.find_addresses(text)),
    "is_address": chain.is_address,
    "language_named": lambda text: language.language_named(text).value,
    "names_a_currency": currency.names_a_currency,
    "suffixes_named": lambda text: sorted(chain.suffixes_named(text)),
}
