use monodrive_core::places;

pub(crate) fn store() -> Result<places::Store, String> {
    places::Store::user().ok_or_else(|| "Couldn’t locate the Monodrive support folder.".into())
}
