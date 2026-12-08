use roicepeak::{
    Error, Result, frontend::Tagger, japanese, phonemes::Syllable, speech_frontend::Language,
};
use serde_json::{Value, json};
use std::{
    io::{self, BufRead, Read, Write},
    path::Path,
};

fn syllable(value: &Syllable, language: Option<Language>) -> Value {
    let tone = match value.code {
        0x3000 => Some(5),
        0x3001..=0x3004 => Some(value.code - 0x3000),
        0x5001..=0x5006 => Some(value.code - 0x5000),
        _ => None,
    };
    let regional =
        language.and_then(|l| roicepeak::speech_frontend::regional::tone_key(l, value.code));
    let lexical = tone
        .and_then(|_| value.reading.chars().last()?.to_digit(10))
        .map(|n| if n == 0 { 5 } else { n })
        .or(tone)
        .or_else(|| regional.as_deref()?.strip_prefix('L')?.parse().ok());
    let stress = match value.code {
        0x4000..=0x4002 => Some(value.code - 0x4000),
        _ => None,
    };
    let phones: Vec<_> = value
        .phones
        .iter()
        .map(|phone| {
            json!({
                "symbol": phone.symbol, "nucleus": phone.nucleus
            })
        })
        .collect();
    let mut result = json!({"reading":value.reading,"code":value.code,"lexical_tone":lexical,
        "tone":tone,"stress":stress,"phones":phones});
    if let Some(key) = regional {
        result["citation_contour"] = json!(key.strip_prefix('C'));
        result["dictionary_phrase_contour"] = json!(key.strip_prefix('D'));
        result["surface_tone"] = Value::Null;
    }
    result
}

pub fn run(name: &str, args: &[String]) -> Result<()> {
    let lang = Language::from_name(name).ok_or_else(|| Error("Unknown text language".into()))?;
    let semantic = args.first().is_some_and(|arg| arg == "--semantic");
    let args = &args[usize::from(semantic)..];
    let lexicon = match args {
        [path, flag, model] if semantic && lang == Language::Mandarin && flag == "--readings" => {
            Some(roicepeak::rnni::SemanticLexicon::load_with_readings(
                Path::new(path),
                Some(Path::new(model)),
            )?)
        }
        [path] if semantic && lang != Language::Japanese => {
            Some(roicepeak::rnni::SemanticLexicon::load(Path::new(path))?)
        }
        _ => None,
    };
    let dict = match (lang, args) {
        (Language::Japanese, [directory]) => {
            let tagger = Tagger::open(Path::new(directory), &[])?;
            let user = tagger.user_dictionary(&[])?;
            Some((tagger, user))
        }
        (Language::Japanese, _) => {
            return Err(Error(
                "Japanese analysis requires a dictionary directory".into(),
            ));
        }
        (_, []) => None,
        (_, _) if lexicon.is_some() => None,
        _ => return Err(Error("Unexpected analysis argument".into())),
    };
    let mut input = io::stdin().lock();
    let mut output = io::BufWriter::new(io::stdout().lock());
    let mut line = String::new();
    loop {
        line.clear();
        if (&mut input).take(524_289).read_line(&mut line)? == 0 {
            break;
        }
        if line.len() > 524_288 {
            return Err(Error("Analysis input line too long".into()));
        }
        let text: String = serde_json::from_str(&line).map_err(|e| Error(e.to_string()))?;
        if text.len() > 65_536 {
            return Err(Error("Sentence is too long".into()));
        }
        let dictionary = dict.as_ref().map(|(tagger, user)| (tagger, user));
        let analysis = if let Some(lexicon) = &lexicon {
            lexicon.analyze(lang, &text)
        } else if semantic {
            lang.analyze_semantic(&text, dictionary)
        } else {
            lang.analyze(&text, dictionary)
        }?;
        let normalized = if lang == Language::Japanese {
            Some(japanese::normalize_with_origins_excluding(
                &text,
                &analysis.normalization_exclusions,
            )?)
        } else {
            None
        };
        let offsets: Vec<_> = text
            .char_indices()
            .map(|(byte, _)| byte)
            .chain(std::iter::once(text.len()))
            .collect();
        let tokens: Vec<_> = analysis.tokens.iter().zip(&analysis.input_ranges).map(|(token,range)| {
            let span = range.clone().map(|r| -> Result<_> {
                if let Some(n) = &normalized {
                    let s = n.original_scalars(r)?;
                    Ok([offsets[s.start],offsets[s.end]])
                } else { Ok([r.start,r.end]) }
            }).transpose()?;
            let syllables: Vec<_> = token.syllables.iter().map(|s| syllable(s, Language::from_token_id(token.language))).collect();
            let mut result = json!({"text":token.text, "source_bytes":span, "language_id":token.language,
                "language":Language::from_token_id(token.language).map(Language::name), "pos":token.pos,
                "syllables":syllables});
            if let Some(entry) = roicepeak::speech_frontend::regional::entry(lang, &token.text) {
                let readings: Vec<_> = entry.readings().map(|(reading, id)| json!({
                    "reading":reading,"source_id":id,
                    "selected":roicepeak::speech_frontend::regional::reading_matches(lang, reading, token.syllables.iter().map(|s| s.reading.as_str()))
                })).collect();
                result["dictionary_readings"] = json!(readings);
                result["incomplete_dictionary_coverage"] = json!(entry.partial());
                result["estimated_reading"] = json!(entry.estimated());
                if let Some((status, forms)) = entry.written_forms() {
                    result["spelling_status"] = json!(status);
                    result["dictionary_headwords"] = json!(forms.collect::<Vec<_>>());
                }
                if let Some([first, _]) = span {
                    let units: Vec<_> = if token.text.chars().count() == syllables.len() {
                        token.text.char_indices().map(|(start, c)| (start, c.len_utf8())).collect()
                    } else if lang == Language::Hokkien {
                        token.text.match_indices('-').map(|(i, _)| i).chain([token.text.len()])
                            .scan(0, |start, end| {
                                let part = (*start, end-*start);
                                *start = end+1;
                                Some(part)
                            }).collect()
                    } else { Vec::new() };
                    if units.len() == syllables.len() {
                        for (i, (offset, len)) in units.into_iter().enumerate() {
                            result["syllables"][i]["source_bytes"] = json!([first+offset, first+offset+len]);
                        }
                    }
                }
            }
            Ok(result)
        }).collect::<Result<_>>()?;
        serde_json::to_writer(
            &mut output,
            &json!({"text":text,"language":name,"tokens":tokens}),
        )
        .map_err(|e| Error(e.to_string()))?;
        output.write_all(b"\n")?;
        output.flush()?;
    }
    Ok(())
}
