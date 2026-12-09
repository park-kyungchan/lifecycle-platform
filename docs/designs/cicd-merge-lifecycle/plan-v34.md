# Schema plan of work: version 33 to 34

| kind | pointer | breaking | heads | migration |
| --- | --- | --- | --- | --- |
| added | /action_types/close_merge | no | 0 | none |
| added | /action_types/declare_trunk | no | 0 | none |
| added | /action_types/mark_merge_installed | no | 0 | none |
| added | /action_types/permit_landing | no | 0 | none |
| changed | /action_types/record_check_run | no | 0 | none |
| added | /action_types/refuse_merge | no | 0 | none |
| added | /action_types/request_merge | no | 0 | none |
| added | /action_types/start_merge | no | 0 | none |
| added | /action_types/sync_trunk | no | 0 | none |
| added | /action_types/withdraw_merge | no | 0 | none |
| added | /functions/sql_ci_flow | no | 0 | none |
| added | /functions/sql_merge_flow | no | 0 | none |
| added | /functions/sql_merge_queue | no | 0 | none |
| changed | /functions/sql_waste | no | 0 | none |
| added | /functions/sql_write_set_overlap | no | 0 | none |
| changed | /grants | no | 0 | none |
| added | /link_types/merge_for_unit | no | 0 | none |
| added | /link_types/merge_install | no | 0 | none |
| added | /link_types/merge_review | no | 0 | none |
| added | /link_types/merge_trunk | no | 0 | none |
| added | /link_types/trunk_active_merge | no | 0 | none |
| added | /object_types/check_run/properties/conclusion | no | 0 | none |
| added | /object_types/check_run/properties/event | no | 0 | none |
| added | /object_types/check_run/properties/external_id | no | 0 | none |
| added | /object_types/check_run/properties/head | no | 0 | none |
| added | /object_types/check_run/properties/pull_request | no | 0 | none |
| added | /object_types/check_run/properties/queued_seconds | no | 0 | none |
| added | /object_types/check_run/properties/repository | no | 0 | none |
| added | /object_types/check_run/properties/run_kind | no | 0 | none |
| added | /object_types/merge | no | 0 | none |
| added | /object_types/trunk | no | 0 | none |
| added | /value_types/merge_mode | no | 0 | none |
| added | /value_types/merge_outcome | no | 0 | none |
| added | /value_types/merge_status | no | 0 | none |
| added | /views/merge_queue | no | 0 | none |

breaking: no
uncovered: 0
plan_sha256: 768bb24049c8f598c52ab179e1123b3b154d6f40e56ea7663cff280df15fc06d
