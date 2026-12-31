"""Executed inside the disposable Authentik server, after the test login request."""
from datetime import timedelta
from time import monotonic, sleep
from django.utils.timezone import now
from authentik.core.models import Application, User
from authentik.crypto.models import CertificateKeyPair
from authentik.flows.models import Flow
from authentik.providers.oauth2.models import AuthorizationCode, OAuth2Provider, ScopeMapping, GrantType

def provider_defaults():
    # HTTP readiness can precede the worker's default blueprint import.
    deadline = monotonic() + 60
    while True:
        authorization = Flow.objects.filter(slug="default-provider-authorization-implicit-consent").first()
        invalidation = Flow.objects.filter(slug="default-provider-invalidation-flow").first()
        key = CertificateKeyPair.objects.filter(name__icontains="Self-signed").first()
        scopes = list(ScopeMapping.objects.filter(scope_name__in=["openid", "profile", "email"]))
        if authorization and invalidation and key and len({s.scope_name for s in scopes}) == 3:
            return authorization, invalidation, key, scopes
        if monotonic() >= deadline:
            raise TimeoutError("Authentik default flows, signing key or OIDC scopes are missing")
        sleep(1)


authorization, invalidation, key, scopes = provider_defaults()
provider, _ = OAuth2Provider.objects.update_or_create(name="Rehearsal", defaults=dict(
    authorization_flow=authorization,
    invalidation_flow=invalidation,
    client_id="dashboard", client_secret=params["secret"],
    grant_types=[GrantType.AUTHORIZATION_CODE],
    signing_key=key,
    _redirect_uris=[{"matching_mode": "strict", "url": params["redirect_uri"]}]))
provider.property_mappings.set(scopes)
Application.objects.get_or_create(slug="tidetable", defaults=dict(provider=provider, name="TideTable"))
for login in params["logins"]:
    user, _ = User.objects.get_or_create(username=login["name"], defaults={"name": login["name"]})
    AuthorizationCode.objects.create(provider=provider, user=user, code=login["code"],
        auth_time=now(), expires=now()+timedelta(minutes=2), nonce=login["nonce"],
        _scope="openid email profile", code_challenge=login["challenge"], code_challenge_method="S256")
