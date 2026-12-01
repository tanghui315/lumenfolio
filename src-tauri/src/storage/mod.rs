mod db;

pub(crate) use db::{
    load_office_proposal_states, open_database, open_index_writer, upsert_office_proposal_state,
    OfficeProposalStateRecord, UpsertOfficeProposalStateInput,
};
