"""Public reference rates per million tokens, in each provider's currency."""
from decimal import Decimal, ROUND_HALF_UP
from functools import lru_cache
import re

# https://developers.openai.com/api/docs/pricing
OPENAI = {
    'gpt-5.4': ('2.50', '.25', '15'), 'gpt-5.4-mini': ('.75', '.075', '4.50'),
    'gpt-5.3-codex': ('1.75', '.175', '14'), 'gpt-5.2': ('1.75', '.175', '14'),
    'gpt-5.6-sol': ('2.50', '.25', '15'),
    'gpt-6.3-astra': ('8', '.40', '40'), 'gpt-6.2-astra': ('8', '.40', '40'),
    'gpt-6.2-sol': ('2', '.10', '10'), 'gpt-6.1-sol': ('2', '.10', '10'),
    'gpt-6-astra': ('10', '1', '50'), 'gpt-6-sol': ('1', '.10', '5'),
    'gpt-6.1-terra': ('1', '.05', '5'), 'gpt-6-luna': ('.10', '.01', '.50'),
}
# https://platform.claude.com/docs/en/about-claude/pricing
ANTHROPIC = {
    'claude-sonnet-4-6': ('3', '.30', '15'), 'claude-sonnet-4-5': ('3', '.30', '15'),
    'claude-sonnet-5': ('2', '.20', '10'), 'claude-opus-4-8': ('5', '.50', '25'),
    'claude-opus-4-7': ('5', '.50', '25'), 'claude-opus-4-6': ('5', '.50', '25'),
    'claude-opus-4-5': ('5', '.50', '25'), 'claude-haiku-4-5': ('1', '.10', '5'),
    'claude-sonnet-5-5': ('2', '.10', '10'), 'claude-opus-5-5': ('4', '.20', '20'),
    'claude-opus-5': ('5', '.50', '25'),
    'claude-haiku-5-5': ('.10', '.01', '.50'),
}
# https://api-docs.deepseek.com/zh-cn/quick_start/pricing/
# Published peak reference rates, independent of the account's billing arrangement.
DEEPSEEK = {
    model: ('2', '.04', '8') for model in (
        'deepseek-flash', 'deepseek-v4-flash', 'deepseek-v4-flash-vision-exp',
        'deepseek-v4.1-flash-1017', 'deepseek-v4.1-flash',
    )
}
DEEPSEEK['deepseek-v4-pro'] = ('9', '.30', '27')
# https://ai.google.dev/gemini-api/docs/pricing
GOOGLE = {'gemini-3.1-flash-lite': ('.25', '.025', '1.50')}
MODEL_ID = re.compile(r'(?:gpt|deepseek|qwen|claude|gemini|kimi|glm|o[134])[-.\da-z]{0,52}')


def model_name(value):
    if isinstance(value, str) and 'sk-' not in value.lower() and MODEL_ID.fullmatch(value.lower()):
        return value.lower()
    return '未知模型'


# V4.1 Flash effective 2026-09-10 12:00 Beijing time.
# https://api-docs.deepseek.com/zh-cn/news/news260910/
PRICE_VERSION = '2026-12-13'
# Historical R1 (2025-02-26 night discount)
DEEPSEEK['deepseek-r1'] = ('4', '1', '16')
# https://help.aliyun.com/zh/model-studio/qwen3-8-27b
CNY = {
    **DEEPSEEK, 'qwen3.8-27b': ('3', '.6', '12'),
    # https://platform.kimi.com/
    'kimi-k3': ('20', '2', '100'),
}
USD = {
    **OPENAI, **ANTHROPIC, **GOOGLE,
    'gemini-4-hydrogen': ('1.5', '.075', '7.5'),
    'gemini-4-neon': ('3', '.15', '15'), 'gemini-4-carbon': ('4', '.2', '20'),
    # https://docs.z.ai/guides/overview/pricing
    'glm-4.7': ('.6', '.11', '2.2'), 'glm-5': ('1', '.2', '3.2'),
    'glm-5.3-flash': ('.15', '.03', '.5'), 'glm-5.3-flashx': ('.37', '.075', '1.25'),
    **{f'glm-5.{n}': ('1.4', '.26', '4.4') for n in range(1, 5)},
}


@lru_cache(maxsize=512)
def canonical(model):
    model = re.sub(r'-[0-9]{8}$', '', model.lower())
    model = re.sub(r'-(?:tiered-)?(?:low|medium|high|max)$', '', model)
    return 'deepseek-r1' if model in ('deepseek-r1-w8a8', 'deepseek-r1-0528') else model


def currency_for(model):
    key = canonical(model)
    return 'CNY' if key in CNY else 'USD' if key in USD else None


def rates(agent, event):
    model = canonical(event.model)
    reference = USD.get(model) or CNY.get(model)
    context = event.input + event.cached + event.cache_write + event.cache_write_hour
    if model == 'claude-haiku-5-5' and reference and context > 100_000:
        return '.50', '.05', '2.50'
    if reference and model in ('gpt-6-astra', 'gpt-6.2-astra') and context > 272_000:
        base, cache, output = map(Decimal, reference)
        return base * 2, cache * 2, output * Decimal('1.5')
    return reference


def estimate(agent, events, *, currency=None):
    micro = Decimal(0)
    minimum = Decimal(0)
    priced = False
    unpriced = set()
    for event in events:
        model = canonical(event.model)
        reference = rates(agent, event)
        if reference is None:
            unpriced.add(event.model)
            continue
        unit = currency_for(model)
        currency = currency or unit
        if currency != unit:
            raise ValueError('Group events by currency before estimating')
        priced = True
        base, cache, output = map(Decimal, reference)
        value = event.input * base + event.cached * cache + event.output * output
        value += event.cache_write * base * Decimal('1.25')
        value += event.cache_write_hour * base * Decimal('2')
        micro += value
        divisor = 4 if model == 'deepseek-r1' else 2 if model in DEEPSEEK else 1
        minimum += value / divisor
    return cost_summary(currency or 'USD', minimum if priced else None, micro if priced else None, unpriced)


def cost_summary(currency, minimum, maximum, unpriced):
    def money(value):
        return str((value / 1_000_000).quantize(Decimal('.01'), ROUND_HALF_UP)) if value is not None else None

    priced = maximum is not None
    return {
        'currency': currency, 'price_version': PRICE_VERSION,
        'millionth_amount': str(maximum) if priced else None,
        'millionth_min': str(minimum) if priced else None,
        'amount': money(maximum), 'amount_min': money(minimum), 'amount_max': money(maximum),
        'pricing_status': ('partial' if priced else 'unpriced') if unpriced else 'priced',
        'unpriced_models': sorted(unpriced),
    }
