"""What ask extraction puts on the wire for each kind of model."""

from __future__ import annotations

from types import SimpleNamespace
from typing import Any

import pytest
from openai import omit

from chatmemory.adapters.llm.asks_extraction import ExtractorConfig, OpenAICompatibleAskExtractor


@pytest.mark.parametrize(("model", "sent"), [("gpt-6-luna", "none"), ("local-qwen3", None)])
async def test_extraction_switches_reasoning_off_for_a_model_that_needs_it(
    model: str, sent: str | None
) -> None:
    calls: list[dict[str, Any]] = []

    async def create(**kwargs: Any) -> Any:
        calls.append(kwargs)
        message = SimpleNamespace(content='{"asks": []}')
        return SimpleNamespace(choices=[SimpleNamespace(message=message)], usage=None)

    config = ExtractorConfig(api_key="k", base_url="https://example.invalid/v1", model=model)
    extractor = OpenAICompatibleAskExtractor(config)
    completions = SimpleNamespace(create=create)
    extractor._client = SimpleNamespace(  # type: ignore[assignment]  # noqa: SLF001
        chat=SimpleNamespace(completions=completions)
    )

    await extractor._call("a message")  # noqa: SLF001

    [call] = calls
    assert (call["model"], call["reasoning_effort"]) == (model, sent or omit)
    assert call["temperature"] == 0.0
