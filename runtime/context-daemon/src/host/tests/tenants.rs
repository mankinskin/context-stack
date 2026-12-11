use super::*;

/// §8 D2: a tenant whose channel closed lives until `lease-idle`
/// without requests, a reconnected channel keeps it, and an ended
/// tenant's secret gets `UnknownTenant`.
#[test]
fn tenants_live_while_their_channel_is_open_or_they_are_active() {
    let f = fixture();
    f.create("g");
    let (a, a_reg) = f.tenant("a");
    let channel = f.host.open_channel(a, noop()).unwrap();
    f.lease(a, LeaseMode::Shared);
    f.host.close_channel(a, channel);
    f.clock.advance(LEASE_IDLE - Duration::from_secs(1));
    assert!(f.host.reap().tenants.is_empty());
    let channel = f.host.open_channel(a, noop()).unwrap();
    f.clock.advance(LEASE_IDLE * 2);
    assert!(f.host.reap().tenants.is_empty());
    assert_eq!(f.leases("g").len(), 1);
    assert_eq!(f.host.authenticate(a_reg.secret.expose()).unwrap(), a);

    f.host.close_channel(a, channel);
    f.clock.advance(LEASE_IDLE);
    assert_eq!(f.host.reap().tenants, [a_reg.public_id]);
    assert!(f.leases("g").is_empty());
    assert!(matches!(f.host.authenticate(a_reg.secret.expose()), Err(ApiError::UnknownTenant)));
    assert_eq!(f.run(Caller::Tenant(a), search("g")).unwrap_err().kind, ErrorKind::UnknownTenant);
}

/// `rename_tenant` changes the name `tenants` reports and nothing else;
/// an ended tenant gets `UnknownTenant`.
#[test]
fn a_renamed_tenant_keeps_its_identity_and_an_ended_one_is_unknown() {
    let f = fixture();
    let (a, a_reg) = f.tenant("a");
    f.host.rename_tenant(a, "a:client").unwrap();
    let tenants = f.host.tenants();
    assert_eq!(tenants.len(), 1);
    assert_eq!(tenants[0].name, "a:client");
    assert_eq!(tenants[0].public_id, a_reg.public_id);
    assert_eq!(f.host.authenticate(a_reg.secret.expose()).unwrap(), a);
    f.host.end_tenant(a);
    assert!(matches!(f.host.rename_tenant(a, "b"), Err(ApiError::UnknownTenant)));
}

#[test]
fn event_channel_limit_is_per_tenant_and_a_closed_slot_is_reusable() {
    let f = fixture();
    let limit = HostConfig::this_process().max_event_channels_per_tenant;
    let (a, _) = f.tenant("a");
    let channels: Vec<_> = (0..limit).map(|_| f.host.open_channel(a, noop()).unwrap()).collect();
    let error = f.host.open_channel(a, noop()).unwrap_err();
    assert!(matches!(error, ApiError::InvalidInput(message)
        if message.contains(&format!("{limit} open event channels"))));

    let (b, _) = f.tenant("b");
    f.host.open_channel(b, noop()).unwrap();

    f.host.close_channel(a, channels[0]);
    f.host.open_channel(a, noop()).unwrap();
    assert!(f.host.open_channel(a, noop()).is_err());
    f.host.end_tenant(a);
    assert!(matches!(f.host.open_channel(a, noop()), Err(ApiError::UnknownTenant)));
    let (replacement, _) = f.tenant("a");
    f.host.open_channel(replacement, noop()).unwrap();
}
