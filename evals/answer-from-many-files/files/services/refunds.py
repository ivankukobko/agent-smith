"""The refunds service client."""

from services.base import Client

BASE_PATH = "/api/refunds"
TIMEOUT_SECS = 60
MAX_RETRIES = 0


class RefundsClient(Client):
    """Talks to the refunds service."""

    def __init__(self, session):
        super().__init__(session, BASE_PATH, timeout=TIMEOUT_SECS, retries=MAX_RETRIES)

    def get(self, item_id):
        return self.request("GET", f"{BASE_PATH}/{item_id}")

    def list(self, page=1):
        return self.request("GET", BASE_PATH, params={"page": page})
