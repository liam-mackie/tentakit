use crate::tool::*;
use sha2::Digest;

pub struct HashTool;

impl Tool for HashTool {
    fn id(&self) -> &'static str {
        "hash"
    }
    fn name(&self) -> &'static str {
        "Hash Generator"
    }
    fn category(&self) -> Category {
        Category::Generate
    }
    fn description(&self) -> &'static str {
        "Compute MD5, SHA-1, SHA-256, or SHA-512 digests."
    }
    fn keywords(&self) -> &'static [&'static str] {
        &["hash", "digest", "sha", "sha256", "sha512", "md5", "checksum"]
    }
    fn params(&self) -> Vec<ParamSpec> {
        vec![ParamSpec::choice(
            "algorithm",
            "Algorithm",
            vec!["sha256", "sha512", "sha1", "md5"],
            "sha256",
        )]
    }
    fn run(&self, input: &Input, params: &Params) -> Result<Output, ToolError> {
        if input.is_empty() {
            return Err(ToolError::NoInput);
        }
        let data = input.bytes();
        let md5 = hex::encode(md5::Md5::digest(&data));
        let sha1 = hex::encode(sha1::Sha1::digest(&data));
        let sha256 = hex::encode(sha2::Sha256::digest(&data));
        let sha512 = hex::encode(sha2::Sha512::digest(&data));

        let body = match params.get_or("algorithm", "sha256") {
            "sha512" => sha512.clone(),
            "sha1" => sha1.clone(),
            "md5" => md5.clone(),
            _ => sha256.clone(),
        };
        let sections = vec![Section::new(
            "Digests",
            vec![
                Row::new("MD5", md5),
                Row::new("SHA-1", sha1),
                Row::new("SHA-256", sha256),
                Row::new("SHA-512", sha512),
            ],
        )];
        Ok(Output::mono(body).with_sections(sections))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn emits_a_row_per_algorithm() {
        let out = HashTool.run(&Input::text("abc"), &Params::new()).unwrap();
        let rows = &out.sections[0].rows;
        assert_eq!(rows.len(), 4);
        assert_eq!(rows[2].key, "SHA-256");
        assert_eq!(
            rows[2].value,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        // body tracks the selected algorithm.
        assert_eq!(out.body, rows[2].value);
    }

    #[test]
    fn body_follows_algorithm_param() {
        let out = HashTool
            .run(&Input::text("abc"), &Params::new().with("algorithm", "md5"))
            .unwrap();
        assert_eq!(out.body, "900150983cd24fb0d6963f7d28e17f72");
    }

    #[test]
    fn empty_input_errors() {
        assert!(HashTool.run(&Input::Empty, &Params::new()).is_err());
    }
}
