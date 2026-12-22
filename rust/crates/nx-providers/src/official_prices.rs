// Rate rows embedded in both the workspace and the Rust source archive.
pub(super) const TABLE: &str = r#"
# First-party standard list prices per million text tokens. '-' denotes no matching rate.
# effective_from is the official effective date when stated, otherwise the verification date.
# provider	model	market	currency	tier	effective_from	effective_until	input	cache_read	cache_write_unspecified	cache_write_5m	cache_write_30m	cache_write_1h	cache_write_12h	output	source
openai	gpt-6.3-astra	intl	USD	<=272k	2026-12-22	-	8	0.4	-	-	10	-	20	40	https://developers.openai.com/api/docs/models/gpt-6.3-astra
openai	gpt-6.3-astra	intl	USD	>272k	2026-12-22	-	16	0.8	-	-	20	-	40	60	https://developers.openai.com/api/docs/models/gpt-6.3-astra
claude	claude-opus-5-6	intl	USD	standard	2026-12-21	-	4	0.2	-	5	-	8	-	20	https://platform.claude.com/docs/en/models/opus-5-6/overview
claude	claude-sonnet-5-6	intl	USD	standard	2026-12-21	-	2	0.1	-	2.5	-	4	-	10	https://platform.claude.com/docs/en/models/sonnet-5-6/overview
gemini	gemini-4-neon	intl	USD	standard	2026-12-22	2027-01-12	3	0.15	3	3	-	-	-	15	https://aistudio.google.com/docs/pricing#gemini-4-neon
gemini	gemini-4-neon	intl	USD	standard	2027-01-12	-	3	0.15	3.75	3.75	-	-	-	15	https://aistudio.google.com/docs/caching#gemini-4-caching-pricing-changes
deepseek	deepseek-flash	intl	USD	peak	2026-12-22	-	0.3	0.006	-	-	-	-	-	1.2	https://api-docs.deepseek.com/quick_start/pricing/
deepseek	deepseek-flash	intl	USD	off-peak	2026-12-22	-	0.15	0.003	-	-	-	-	-	0.6	https://api-docs.deepseek.com/quick_start/pricing/
deepseek	deepseek-v4-pro	intl	USD	peak	2026-12-22	-	1.32	0.044	-	-	-	-	-	3.96	https://api-docs.deepseek.com/quick_start/pricing/
deepseek	deepseek-v4-pro	intl	USD	off-peak	2026-12-22	-	0.66	0.022	-	-	-	-	-	1.98	https://api-docs.deepseek.com/quick_start/pricing/
deepseek	deepseek-flash	cn	CNY	peak	2026-12-22	-	2	0.04	-	-	-	-	-	8	https://api-docs.deepseek.com/zh-cn/quick_start/pricing/
deepseek	deepseek-flash	cn	CNY	off-peak	2026-12-22	-	1	0.02	-	-	-	-	-	4	https://api-docs.deepseek.com/zh-cn/quick_start/pricing/
deepseek	deepseek-v4-pro	cn	CNY	peak	2026-12-22	-	9	0.3	-	-	-	-	-	27	https://api-docs.deepseek.com/zh-cn/quick_start/pricing/
deepseek	deepseek-v4-pro	cn	CNY	off-peak	2026-12-22	-	4.5	0.15	-	-	-	-	-	13.5	https://api-docs.deepseek.com/zh-cn/quick_start/pricing/
kimi	kimi-k3.1-pro	intl	USD	standard	2026-12-22	-	2	0.2	-	2	-	4	-	10	https://platform.kimi.ai/docs/pricing/chat
kimi	kimi-k3.1-pro	cn	CNY	standard	2026-12-22	-	13	1.3	-	13	-	26	-	68	https://platform.kimi.com/docs/pricing/chat
glm	glm-5.4	intl	USD	standard	2026-12-22	-	1.4	0.26	-	-	-	-	-	4.4	https://docs.z.ai/guides/overview/pricing
glm	glm-5.3	intl	USD	standard	2026-12-22	-	1.4	0.26	-	-	-	-	-	4.4	https://docs.z.ai/guides/overview/pricing
"#;
