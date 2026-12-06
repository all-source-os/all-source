use super::FailedPoll;
use crate::Error;

fn taken_by_three(error: Error) -> Vec<Error> {
    let failed = FailedPoll::new(error);
    (0..3).map(|_| failed.take()).collect()
}

#[test]
fn every_loop_sharing_a_failed_poll_gets_the_same_variant() {
    for errors in [
        taken_by_three(Error::Protocol("token service answered nothing".into())),
        taken_by_three(Error::Api {
            status: 401,
            message: "expired".into(),
            body: None,
        }),
        taken_by_three(Error::Json(serde::de::Error::custom("bad token body"))),
    ] {
        let first = std::mem::discriminant(&errors[0]);
        assert!(
            errors.iter().all(|e| std::mem::discriminant(e) == first),
            "{errors:?}"
        );
        assert!(
            errors
                .iter()
                .all(|e| e.to_string() == errors[0].to_string()),
            "{errors:?}"
        );
    }
}

#[test]
fn an_unauthorized_failure_stays_unauthorized_for_every_loop() {
    let errors = taken_by_three(Error::Api {
        status: 401,
        message: "expired".into(),
        body: None,
    });
    assert!(errors.iter().all(Error::is_unauthorized), "{errors:?}");
}
