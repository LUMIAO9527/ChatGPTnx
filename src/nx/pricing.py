"""Public reference rates per million tokens, in each provider's currency."""
from decimal import Decimal, ROUND_HALF_UP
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


def rates(agent, event):
    model = re.sub(r'-\d{8}$', '', event.model)
    if agent == 'dsh':
        return DEEPSEEK.get(model) if event.provider in ('deepseek', 'deepseek-official') else None
    if agent == 'antigravity' and model.startswith('claude-'):
        # The transcript appends the reasoning effort to some known model IDs.
        model = re.sub(r'-(?:low|medium|high|max)$', '', model)
    reference = ANTHROPIC.get(model) if agent == 'claude' else (
        GOOGLE.get(model) or ANTHROPIC.get(model) or OPENAI.get(model)
        if agent != 'codex' else OPENAI.get(model))
    context = event.input + event.cached + event.cache_write + event.cache_write_hour
    if model == 'claude-haiku-5-5' and reference and context > 100_000:
        return '.50', '.05', '2.50'
    if reference and model in ('gpt-6-astra', 'gpt-6.2-astra') and context > 272_000:
        base, cache, output = map(Decimal, reference)
        return base * 2, cache * 2, output * Decimal('1.5')
    return reference


def estimate(agent, events, *, currency=None):
    micro = Decimal(0)
    priced = False
    unpriced = set()
    for event in events:
        reference = DEEPSEEK.get(event.model) if currency == 'CNY' else rates(agent, event)
        if reference is None:
            unpriced.add(event.model)
            continue
        priced = True
        base, cache, output = map(Decimal, reference)
        micro += event.input * base + event.cached * cache + event.output * output
        micro += event.cache_write * base * Decimal('1.25')
        micro += event.cache_write_hour * base * Decimal('2')
    return {
        'currency': currency or ('CNY' if agent == 'dsh' else 'USD'),
        'millionth_amount': str(micro) if priced else None,
        'amount': str((micro / 1_000_000).quantize(Decimal('.01'), ROUND_HALF_UP)) if priced else None,
        'pricing_status': ('partial' if priced else 'unpriced') if unpriced else 'priced',
        'unpriced_models': sorted(unpriced),
    }
