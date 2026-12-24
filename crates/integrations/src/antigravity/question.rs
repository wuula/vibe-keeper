//! ADR0410: agy's native `ask_question` dialog. Keys that answer an untouched dialog, and the
//! answers agy recorded for it, read back from the transcript as the only confirmation.
use super::{AgyError, AgyTranscriptFile, read_steps};
use crate::interaction::AgyChoice;
use vibe_protocol::{HostToolInput, HostToolKey, InteractionQuestion};

/// The agy tool whose calls the question Hooks match.
pub const AGY_QUESTION_TOOL: &str = "ask_question";
/// Tool events registered for [`AGY_QUESTION_TOOL`] only.
pub const AGY_QUESTION_EVENTS: [&str; 2] = ["PreToolUse", "PostToolUse"];
/// Appended to the Hook command of the question events; the helper then never prints `{}`
/// for `PreToolUse`, which agy would take as "deny".
pub const AGY_QUESTION_FLAG: &str = "--question";

/// What to type into the dialog and the answer each question must then show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgyAnswerPlan {
    pub inputs: Vec<HostToolInput>,
    pub expected: Vec<String>,
}

fn key(key: HostToolKey) -> HostToolInput {
    HostToolInput::Key { key }
}

fn downs(inputs: &mut Vec<HostToolInput>, count: usize) {
    inputs.extend(std::iter::repeat_n(key(HostToolKey::Down), count));
}

/// Keys for a dialog that is still as agy opened it: first question, cursor on the first
/// option, nothing toggled. Verified with agy 1.5.15: ↑/↓ move (no wrap), space toggles a
/// multi-select option, → goes to the next question, enter selects a single option (and
/// moves on) or submits on the last question, "Write-in..." follows the options and takes
/// enter, the text, enter.
/// # Errors
/// Rejects a choice list that does not match the questions.
pub fn agy_answer_plan(
    questions: &[InteractionQuestion],
    choices: &[AgyChoice],
) -> Result<AgyAnswerPlan, crate::InteractionError> {
    use crate::InteractionError::InvalidAnswer;
    if questions.is_empty() || questions.len() != choices.len() {
        return Err(InvalidAnswer);
    }
    let mut inputs = Vec::new();
    let mut expected = Vec::new();
    for (index, (question, choice)) in questions.iter().zip(choices).enumerate() {
        let last = index + 1 == questions.len();
        match choice {
            AgyChoice::Text(text) => {
                downs(&mut inputs, question.options.len());
                inputs.push(HostToolInput::Enter);
                inputs.push(HostToolInput::Paste { text: text.clone() });
                inputs.push(HostToolInput::Enter);
                expected.push(text.clone());
            }
            AgyChoice::Options(indices) if question.multiple => {
                let mut cursor = 0;
                let mut labels = Vec::new();
                for &option in indices {
                    if option < cursor || option >= question.options.len() {
                        return Err(InvalidAnswer);
                    }
                    downs(&mut inputs, option - cursor);
                    inputs.push(key(HostToolKey::Space));
                    cursor = option;
                    labels.push(question.options[option].label.as_str());
                }
                if labels.is_empty() {
                    return Err(InvalidAnswer);
                }
                inputs.push(if last {
                    HostToolInput::Enter
                } else {
                    key(HostToolKey::Right)
                });
                expected.push(labels.join(", "));
            }
            AgyChoice::Options(indices) => {
                let [option] = indices.as_slice() else {
                    return Err(InvalidAnswer);
                };
                let label = question.options.get(*option).ok_or(InvalidAnswer)?;
                downs(&mut inputs, *option);
                inputs.push(HostToolInput::Enter);
                expected.push(label.label.clone());
            }
        }
    }
    Ok(AgyAnswerPlan { inputs, expected })
}

/// The answers agy recorded for the question asked at `step_index` (the Hook's `stepIdx`):
/// the `A<n>: <answer>` lines of that `GENERIC` step, in order. `None` while the step is not
/// written yet; a step of another kind or without numbered answers gives an empty list.
/// # Errors
/// Fails on unreadable or oversize transcripts.
pub fn read_agy_question_answers(
    file: &AgyTranscriptFile,
    step_index: u64,
) -> Result<Option<Vec<String>>, AgyError> {
    let steps = match read_steps(file) {
        Ok(steps) => steps,
        // Not written yet at all.
        Err(AgyError::Unreadable) if !file.path.exists() => return Ok(None),
        Err(error) => return Err(error),
    };
    let Some(step) = steps
        .iter()
        .find(|step| step["step_index"].as_u64() == Some(step_index))
    else {
        return Ok(None);
    };
    if step["type"] != "GENERIC" {
        return Ok(Some(Vec::new()));
    }
    let content = step["content"].as_str().unwrap_or_default();
    let mut answers = Vec::new();
    for line in content.lines() {
        let Some((number, answer)) = line
            .strip_prefix('A')
            .and_then(|rest| rest.split_once(": "))
        else {
            continue;
        };
        if number.is_empty() || !number.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        if number.parse::<usize>().ok() != Some(answers.len() + 1) {
            return Ok(Some(Vec::new()));
        }
        // agy uses the same text for skipping. Even an option/write-in with that spelling
        // cannot prove this phone answer was accepted rather than skipped on the computer.
        if answer.trim() == "User Skipped" {
            return Ok(Some(Vec::new()));
        }
        answers.push(answer.trim().to_owned());
    }
    Ok(Some(answers))
}
