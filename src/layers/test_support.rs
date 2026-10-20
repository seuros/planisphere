use super::Candidate;

pub fn candidate(schema: &str, function: &str, args: &[&str], comment: Option<&str>) -> Candidate {
    Candidate {
        schema: schema.to_owned(),
        function: function.to_owned(),
        arg_types: args.iter().map(|&a| a.to_owned()).collect(),
        comment: comment.map(str::to_owned),
        security_definer: false,
    }
}
