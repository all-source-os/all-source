"use client";

import {
  Button,
  Card,
  CardContent,
  CardDescription,
  CardFooter,
  CardHeader,
  CardTitle,
  Input,
  Label,
} from "@allsource/ui";
import { useState } from "react";
import { createTenant, type Tenant, tenantIdProblem } from "@/lib/tenants-api";

interface CreateTenantDialogProps {
  open: boolean;
  onClose: () => void;
  onCreated: (tenant: Tenant) => void;
}

/**
 * Operator-created tenant with no owner account. A service authenticates with
 * client keys (register one, or set a JWKS source on the tenant page); an
 * owner can join later through an owner invitation.
 */
export function CreateTenantDialog({ open, onClose, onCreated }: CreateTenantDialogProps) {
  const [id, setId] = useState("");
  const [name, setName] = useState("");
  const [description, setDescription] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  if (!open) return null;

  const trimmedId = id.trim();
  const idProblem = trimmedId === "" ? null : tenantIdProblem(trimmedId);
  const ready = !busy && trimmedId !== "" && idProblem === null && name.trim() !== "";

  const close = () => {
    if (busy) return;
    setError(null);
    onClose();
  };

  const submit = async () => {
    setBusy(true);
    setError(null);
    try {
      const tenant = await createTenant({
        id: trimmedId,
        name: name.trim(),
        description: description.trim() || undefined,
      });
      setId("");
      setName("");
      setDescription("");
      onCreated(tenant);
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to create tenant");
    } finally {
      setBusy(false);
    }
  };

  return (
    <div
      className="fixed inset-0 z-50 flex items-center justify-center"
      data-testid="create-tenant-dialog"
    >
      <button
        type="button"
        aria-label="Close"
        className="fixed inset-0 cursor-default bg-background/80 backdrop-blur-sm"
        onClick={close}
      />
      <Card className="relative z-50 w-full max-w-md mx-4">
        <CardHeader>
          <CardTitle>Create tenant</CardTitle>
          <CardDescription>
            The tenant starts with no owner and no subscription. Give its service a client key or a
            JWKS source on the tenant page.
          </CardDescription>
        </CardHeader>
        <CardContent className="space-y-3">
          <div className="space-y-1.5">
            <Label htmlFor="create-tenant-id" className="text-xs text-muted-foreground">
              Tenant id (permanent)
            </Label>
            <Input
              id="create-tenant-id"
              value={id}
              onChange={(e) => setId(e.target.value)}
              placeholder="ready-play-days"
              autoComplete="off"
              data-testid="create-tenant-id"
            />
            {idProblem && (
              <p className="text-xs text-red-500" data-testid="create-tenant-id-problem">
                {idProblem}
              </p>
            )}
          </div>
          <div className="space-y-1.5">
            <Label htmlFor="create-tenant-name" className="text-xs text-muted-foreground">
              Name
            </Label>
            <Input
              id="create-tenant-name"
              value={name}
              onChange={(e) => setName(e.target.value)}
              placeholder="Ready Play Days"
              autoComplete="off"
              data-testid="create-tenant-name"
            />
          </div>
          <div className="space-y-1.5">
            <Label htmlFor="create-tenant-description" className="text-xs text-muted-foreground">
              Description (optional)
            </Label>
            <Input
              id="create-tenant-description"
              value={description}
              onChange={(e) => setDescription(e.target.value)}
              autoComplete="off"
              data-testid="create-tenant-description"
            />
          </div>
          {error && (
            <p className="text-sm text-red-500" data-testid="create-tenant-error">
              {error}
            </p>
          )}
        </CardContent>
        <CardFooter className="flex justify-end gap-2">
          <Button
            variant="outline"
            onClick={close}
            disabled={busy}
            data-testid="create-tenant-cancel-btn"
          >
            Cancel
          </Button>
          <Button onClick={submit} disabled={!ready} data-testid="create-tenant-submit-btn">
            {busy ? "Creating…" : "Create tenant"}
          </Button>
        </CardFooter>
      </Card>
    </div>
  );
}
