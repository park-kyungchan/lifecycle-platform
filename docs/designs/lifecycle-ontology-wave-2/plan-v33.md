# Schema plan of work: version 32 to 33

| kind | pointer | breaking | heads | migration |
| --- | --- | --- | --- | --- |
| changed | /action_types/close_run | no | 0 | none |
| added | /action_types/grant_owner_word | no | 0 | none |
| changed | /action_types/lift_hold | no | 0 | none |
| changed | /action_types/merge_unit | no | 0 | none |
| changed | /action_types/record_check_run | no | 0 | none |
| changed | /action_types/record_session | no | 0 | none |
| added | /action_types/revoke_owner_word | no | 0 | none |
| changed | /action_types/start_install | no | 0 | none |
| changed | /action_types/start_unit_review | no | 0 | none |
| changed | /action_types/supersede_request | no | 0 | none |
| added | /action_types/use_owner_word | no | 0 | none |
| added | /functions/sql_owner_words | no | 0 | none |
| added | /functions/sql_relevels | no | 0 | none |
| added | /functions/sql_waste | no | 0 | none |
| changed | /grants | no | 0 | none |
| added | /link_types/hold_lift_word | no | 0 | none |
| added | /link_types/install_owner_word | no | 0 | none |
| added | /link_types/owner_word_artifact | no | 0 | none |
| added | /link_types/owner_word_hold | no | 0 | none |
| added | /link_types/owner_word_request | no | 0 | none |
| added | /link_types/review_author_run | no | 0 | none |
| changed | /object_types/check_run/properties/exit_code | no | 0 | none |
| added | /object_types/check_run/properties/reason | no | 0 | none |
| added | /object_types/check_run/properties/reported_by | no | 0 | none |
| added | /object_types/hold/properties/lift_word | no | 0 | none |
| added | /object_types/hold/properties/lifted_at | no | 0 | none |
| added | /object_types/install/properties/owner_word | no | 0 | none |
| added | /object_types/owner_word | no | 0 | none |
| added | /object_types/review/properties/author_family | no | 0 | none |
| added | /object_types/review/properties/author_run | no | 0 | none |
| added | /object_types/review/properties/family | no | 0 | none |
| added | /object_types/review/properties/runtime | no | 0 | none |
| added | /object_types/run/properties/duration_seconds | no | 0 | none |
| added | /object_types/run/properties/end_state | no | 0 | none |
| added | /object_types/unit/properties/merged_at | no | 0 | none |
| added | /value_types/act_class | no | 0 | none |
| added | /value_types/model_family | no | 0 | none |
| added | /value_types/owner_word_status | no | 0 | none |

breaking: no
uncovered: 0
plan_sha256: 595235b45afc9cb1fbd37792c879e2a9f0a1c92d7ba5424b7c4c4a9a296fd804