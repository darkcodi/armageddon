//! Prepare the first settings before launching a provider. Only a locally
//! selected built-in may receive a saved credential from a direct connection.
use super::*;
use armageddon_bridge::sdk::Settings;
use std::path::Path;

impl State {
    pub(in crate::backend) fn connect_builtin(
        &mut self,
        root: &Path,
        source: Source,
        name: String,
        previous: Option<(Id, u64)>,
        mut settings: p::SettingsPut,
        history: crate::history::Lookback,
    ) -> Result<(), String> {
        workspace::text(&name, 128)?;
        if self.demo || root.is_symlink() {
            return Err("Cannot create bridge state".into());
        }
        let schema = providers::schema(source)?;
        let values = providers::values(&settings);
        providers::validate(source, &values)?;
        let old = if let Some((id, revision)) = previous {
            Some(
                self.connection(id)
                    .filter(|c| {
                        c.source == source
                            && c.wire.is_none()
                            && !c.enabled
                            && c.revision == revision
                    })
                    .ok_or("Connection changed. Reopen the bridge.")?,
            )
        } else {
            None
        };
        if self.connections.iter().any(|c| {
            c.builtin() == Some(source) && (old.is_none() || c.wire.is_some() && c.enabled)
        }) {
            return Err(format!(
                "A {} bridge already exists. Pause it before reconnecting this account.",
                source.name()
            ));
        }
        if source.needs_token() {
            let field: p::Name = providers::token_field(source)
                .parse()
                .map_err(|_| "Invalid token name")?;
            if !settings.secrets.contains_key(&field) {
                let old = old
                    .filter(|c| !c.credential.is_empty() && providers::same_destination(c, &values))
                    .ok_or("Enter a new token for this account.")?;
                let token = bridges::secret(old)?;
                settings
                    .secrets
                    .insert(field.clone(), Some(p::Secret::new(token.to_string())));
            }
            providers::check_token(settings.secrets.get(&field).and_then(Option::as_ref))?;
        }
        // A fresh ID keeps historical events out of the new account's action scope.
        let key = self.add_registration(
            BridgeMode::Builtin(source),
            name,
            source.name().into(),
            &token()?,
        )?;
        let result = Settings::initialize(
            &root.join(&key),
            &schema,
            runner::Keyring(key.clone()),
            settings,
            |s| providers::problems(source, s.values()),
        );
        if result.is_err() {
            let _ = bridges::forget(&key);
            return Err("Could not save settings. Check the bridge folder and unlock your credential store.".into());
        }
        if let Some(c) = self.connections.last_mut() {
            c.history.wanted = history;
        }
        if let Some((id, _)) = previous {
            self.invalidate(id);
            self.connections.retain(|c| c.id != id);
        }
        self.setup.skipped.retain(|s| *s != source);
        self.follow_setup();
        Ok(())
    }
}
