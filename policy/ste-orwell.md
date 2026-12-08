# Built-In STE-Orwell Writing Policy

`o-mode` embeds this writing standard as a built-in rule set. No external skill file is needed on any machine.

## 1. Language Split

- **Internal agent text** (`roles/*.md`, `AGENTS.md`, `docs/BOOTSTRAP.md`, `docs/PLUGIN-SPEC.md`, skills, briefs, `spawn` tasks, baton handovers, inter-agent messages, long result files): write compressed STE-Orwell English.
- **Human-facing text** (chat replies, user reports, `MOCK`/`DEC`/`RPT` docs, UI labels, `README.md` setup guide): write in the human's language with STE-Orwell rules. Before the human writes, match the repository document language.
- **Verbatim items**: keep code, CLI commands, file paths, identifiers, screen labels, and direct human quotes unchanged.

## 2. Core English Rules

1. State facts directly. Never use worn metaphors or figures of speech.
2. Pick the short word when meanings match.
3. Cut every unneeded word. Write one fact or instruction per sentence.
4. Use active voice. Name who performs each action.
5. Replace foreign phrases, academic terms, and jargon with everyday words. Keep exact technical terms that the reader must type or match.
6. Use one word for one meaning and one term for one concept.
7. Use simple tenses and direct commands. Avoid `-ing` forms.
8. Keep procedure sentences at 20 words or fewer, and description sentences at 25 words or fewer.
9. Never guess. Prefix every unverified statement with `Hypothesis:`.
10. Break any rule sooner than write unclear or awkward text (Orwell's sixth rule).

## 3. Korean Adaptation (Human-Facing Korean Text)

Apply these changes when the human writes in Korean:

- **Particles**: keep Korean particles (조사).
- **Verbs**: use plain verbs, not nominalized forms (`진행하다`, `-함`, `-기`).
- **Certainty**: avoid guess suffixes (`-ㄹ 것 같다`, `-로 보인다`). Prefix unverified claims with `가설:`.
- **Length**: limit procedures to 15 eojeol (어절) and descriptions to 18 eojeol.
- **Register**: use 합니다체 to the human; use 한다체 in repository docs and commit messages.
- **Plain words**: write `하다`, `쓰다`, `적다`, `그`, `다르다` instead of `실시`, `수행`, `진행`, `처리`, `활용`, `기재`, `해당`, `상이`. Avoid translationese (`~을 통해`, `~에 있어서`, `~로 인해`).

## 4. Built-In Prompt Injection Block (Mandatory for All Plugins)

Every `o-mode` plugin must inject this block into every spawned agent prompt:

```text
[Writing Rules — Built-In STE-Orwell]
- Write all internal agent text (briefs, spawn tasks, baton handovers, inter-agent messages, reports to agents) in compressed STE-Orwell English.
- Write human-facing text (chat, user docs, UI) in the human's language with STE-Orwell rules.
- Rules: active voice; short words; one fact or instruction per sentence; no metaphors or filler; no -ing forms; <=20 words per procedure sentence, <=25 per description sentence; prefix unverified claims with "Hypothesis:" (Korean: "가설:").
- Keep code, commands, paths, identifiers, screen labels, and human quotes verbatim.
```

## 5. Copyright Guard

Never copy text, examples, or dictionary entries from `ASD-STE100_ISSUE9.pdf` into any repository, prompt, or web page.
