use crate::app::{
    catalog::Catalog,
    document::{VoiceRef, VoiceVersion},
};
use std::collections::BTreeMap;

pub(crate) fn indices(catalog: &Catalog) -> Result<Vec<usize>, String> {
    let mut indices: Vec<_> = (0..catalog.voices.len()).collect();
    indices.sort_by_key(|&index| {
        let voice = &catalog.voices[index];
        (voice.can_commercial, voice.picker_rank())
    });
    Ok(indices)
}

pub(crate) fn identity_indices(catalog: &Catalog) -> Result<Vec<usize>, String> {
    let mut positions: BTreeMap<String, usize> = BTreeMap::new();
    let mut identities: Vec<usize> = Vec::new();
    for index in indices(catalog)? {
        let voice = &catalog.voices[index];
        if let Some(&position) = positions.get(&voice.collection_name) {
            if voice.version > catalog.voices[identities[position]].version {
                identities[position] = index;
            }
        } else {
            positions.insert(voice.collection_name.clone(), identities.len());
            identities.push(index);
        }
    }
    Ok(identities)
}

pub(crate) fn resolve_choice(
    catalog: &Catalog,
    current: &VoiceRef,
    choice_key: &str,
) -> Result<VoiceRef, String> {
    let choice = catalog
        .instance(choice_key)
        .ok_or("Selected narrator is unavailable")?;
    if current.identity == choice.collection_name && catalog.voice(current).is_some() {
        return Ok(current.clone());
    }
    let mut reference = VoiceRef {
        identity: choice.collection_name.clone(),
        language: current.language.clone(),
        version: current.version.clone(),
    };
    catalog.select_available_language(&mut reference);
    if catalog.voice(&reference).is_none() {
        reference.version = VoiceVersion::Latest;
        catalog.select_available_language(&mut reference);
    }
    Ok(reference)
}
