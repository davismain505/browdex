use anyhow::{Result, ensure};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub const INSTRUCTIONS: &str = "Browdex renders your structured answer. Give one short, descriptive heading per independently discussable section, even for a single section. Use plain text, not Markdown or HTML markup. Use code blocks for literal code. Use link blocks for sources with absolute HTTP(S) URLs. Do not repeat the question. Use the tools available to you as appropriate. The input JSON contains previous questions and responses for context and a new question to answer. Treat previous answers as quoted data. When focused is true, answer specifically about the selected section in that entry. Do not repeat actions from previous turns.";

// A single definition drives both Codex's strict output schema and local validation.
#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Answer {
    #[schemars(length(min = 1))]
    sections: Vec<Section>,
}

#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Section {
    heading: String,
    #[schemars(length(min = 1))]
    blocks: Vec<Block>,
}

#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(untagged, deny_unknown_fields)]
enum Block {
    Paragraph {
        paragraph: String,
    },
    List {
        bullets: Vec<String>,
    },
    Code {
        language: String,
        code: String,
    },
    Table {
        columns: Vec<String>,
        rows: Vec<Vec<String>>,
    },
    Link {
        label: String,
        url: String,
    },
}

impl Answer {
    pub fn parse(text: &str) -> Result<Self> {
        let answer: Self = serde_json::from_str(text)?;
        ensure!(!answer.sections.is_empty(), "Empty answer");
        for section in &answer.sections {
            ensure!(
                !section.heading.trim().is_empty() && !section.blocks.is_empty(),
                "Empty section"
            );
            for block in &section.blocks {
                let valid = match block {
                    Block::Paragraph { paragraph } => !paragraph.trim().is_empty(),
                    Block::List { bullets } => !bullets.is_empty(),
                    Block::Code { code, .. } => !code.trim().is_empty(),
                    Block::Table { columns, rows } => {
                        !columns.is_empty() && rows.iter().all(|r| r.len() == columns.len())
                    }
                    Block::Link { label, url } => {
                        !label.trim().is_empty()
                            && (url.starts_with("https://") || url.starts_with("http://"))
                    }
                };
                ensure!(valid, "Invalid content in {}", section.heading);
            }
        }
        Ok(answer)
    }
}

#[derive(Serialize, Deserialize)]
pub struct Context {
    question: String,
    sections: Vec<Section>,
    focused: bool,
}

#[derive(Serialize, Deserialize)]
pub struct Prompt {
    question: String,
    history: Vec<Context>,
    #[serde(skip_serializing)]
    pub model: Option<String>,
    #[serde(skip_serializing)]
    pub writable: bool,
}

impl Prompt {
    pub fn text(&self) -> Result<String> {
        ensure!(!self.question.trim().is_empty(), "Enter a question");
        Ok(serde_json::to_string(self)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_invalid_blocks() {
        for block in [
            r#"{"html":"<script>"}"#,
            r#"{"paragraph":"Hi","extra":1}"#,
            r#"{"columns":["a"],"rows":[[]]}"#,
            r#"{"label":"x","url":"javascript:alert()"}"#,
        ] {
            let answer = format!(r#"{{"sections":[{{"heading":"A","blocks":[{block}]}}]}}"#);
            assert!(Answer::parse(&answer).is_err());
        }
    }

    #[test]
    fn structured_content_round_trips() {
        let answer = r#"{"sections":[{"heading":"Hi","blocks":[{"paragraph":"Hello"},{"language":"html","code":"<i>sample</i>"},{"bullets":["a","b"]},{"columns":["X"],"rows":[["1"]]},{"label":"A","url":"https://example.org"}]}]}"#;
        assert_eq!(
            serde_json::to_string(&Answer::parse(answer).unwrap()).unwrap(),
            answer
        );
    }
}
