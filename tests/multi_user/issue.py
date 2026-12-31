"""Executed inside the disposable Authentik server, after the test login request."""
from datetime import timedelta
from django.utils.timezone import now
from authentik.core.models import Application, User
from authentik.crypto.models import CertificateKeyPair
from authentik.flows.models import Flow
from authentik.providers.oauth2.models import AuthorizationCode, OAuth2Provider, ScopeMapping, GrantType

provider, _ = OAuth2Provider.objects.update_or_create(name="Rehearsal", defaults=dict(
    authorization_flow=Flow.objects.get(slug="default-provider-authorization-implicit-consent"),
    invalidation_flow=Flow.objects.get(slug="default-provider-invalidation-flow"),
    client_id="dashboard", client_secret=params["secret"],
    grant_types=[GrantType.AUTHORIZATION_CODE],
    signing_key=CertificateKeyPair.objects.filter(name__icontains="Self-signed").first(),
    _redirect_uris=[{"matching_mode": "strict", "url": params["redirect_uri"]}]))
assert provider.signing_key
provider.property_mappings.set(ScopeMapping.objects.filter(scope_name__in=["openid", "profile", "email"]))
Application.objects.get_or_create(slug="tidetable", defaults=dict(provider=provider, name="TideTable"))
for login in params["logins"]:
    user, _ = User.objects.get_or_create(username=login["name"], defaults={"name": login["name"]})
    AuthorizationCode.objects.create(provider=provider, user=user, code=login["code"],
        auth_time=now(), expires=now()+timedelta(minutes=2), nonce=login["nonce"],
        _scope="openid email profile", code_challenge=login["challenge"], code_challenge_method="S256")
