use crate::tool::*;
use heck::{
    ToKebabCase, ToLowerCamelCase, ToShoutySnakeCase, ToSnakeCase, ToTitleCase, ToUpperCamelCase,
};

pub struct CaseConvert;

impl Tool for CaseConvert {
    fn id(&self) -> &'static str {
        "case.convert"
    }
    fn name(&self) -> &'static str {
        "Case Converter"
    }
    fn category(&self) -> Category {
        Category::Text
    }
    fn description(&self) -> &'static str {
        "Convert identifiers between camel, snake, kebab, and other cases."
    }
    fn keywords(&self) -> &'static [&'static str] {
        &["case", "camel", "snake", "kebab", "pascal", "constant", "title", "rename"]
    }
    fn params(&self) -> Vec<ParamSpec> {
        vec![ParamSpec::choice(
            "to",
            "To",
            vec!["camel", "pascal", "snake", "kebab", "constant", "title", "upper", "lower"],
            "snake",
        )]
    }
    fn run(&self, input: &Input, params: &Params) -> Result<Output, ToolError> {
        if input.is_empty() {
            return Err(ToolError::NoInput);
        }
        let to = params.get_or("to", "snake");
        let out =
            input.as_str().lines().map(|line| convert(line, to)).collect::<Vec<_>>().join("\n");
        Ok(Output::mono(out))
    }
}

fn convert(line: &str, to: &str) -> String {
    match to {
        "camel" => line.to_lower_camel_case(),
        "pascal" => line.to_upper_camel_case(),
        "kebab" => line.to_kebab_case(),
        "constant" => line.to_shouty_snake_case(),
        "title" => line.to_title_case(),
        "upper" => line.to_uppercase(),
        "lower" => line.to_lowercase(),
        _ => line.to_snake_case(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(text: &str, to: &str) -> String {
        CaseConvert.run(&Input::text(text), &Params::new().with("to", to)).unwrap().body
    }

    #[test]
    fn common_cases() {
        assert_eq!(run("hello world", "snake"), "hello_world");
        assert_eq!(run("hello world", "camel"), "helloWorld");
        assert_eq!(run("hello world", "pascal"), "HelloWorld");
        assert_eq!(run("hello world", "kebab"), "hello-world");
        assert_eq!(run("hello world", "constant"), "HELLO_WORLD");
    }

    #[test]
    fn default_is_snake() {
        let out = CaseConvert.run(&Input::text("SomeValue"), &Params::new()).unwrap();
        assert_eq!(out.body, "some_value");
    }

    #[test]
    fn applies_per_line() {
        assert_eq!(run("fooBar\nbazQux", "kebab"), "foo-bar\nbaz-qux");
    }

    #[test]
    fn upper_and_lower_are_literal() {
        assert_eq!(run("Hello World", "upper"), "HELLO WORLD");
        assert_eq!(run("Hello World", "lower"), "hello world");
    }

    #[test]
    fn empty_input_errors() {
        assert!(CaseConvert.run(&Input::Empty, &Params::new()).is_err());
    }
}
