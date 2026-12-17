"""The wishlists service client."""

from services.base import Client

BASE_PATH = "/api/wishlists"
TIMEOUT_SECS = 5
MAX_RETRIES = 3


class WishlistsClient(Client):
    """Talks to the wishlists service."""

    def __init__(self, session):
        super().__init__(session, BASE_PATH, timeout=TIMEOUT_SECS, retries=MAX_RETRIES)

    def get(self, item_id):
        return self.request("GET", f"{BASE_PATH}/{item_id}")

    def list(self, page=1):
        return self.request("GET", BASE_PATH, params={"page": page})
